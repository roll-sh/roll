//! ANALYZE keeps of its sample what the statistics need, and that up to a limit (`workmem::Held`): past it the rows are read again by their
//! keys, and the columns looked at a few at a time. The statistics are the same.

mod common;

use pg_engine::exec::{dml::SAMPLED_AGAIN, workmem::with_rewrite_memory};
use pg_engine::session::Session;
use std::sync::atomic::Ordering::Relaxed;

fn rows(s: &mut Session, q: &str) -> Vec<String> {
    s.query(q).unwrap().last().unwrap().rows.iter().map(|r| format!("{r:?}")).collect()
}

fn statistics(mem: usize) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "sample");
    s.query("CREATE FUNCTION wide(int, int) RETURNS text LANGUAGE sql IMMUTABLE AS $$SELECT string_agg(md5(($1 * 7919 + h)::text), '') FROM generate_series(1, $2) h$$").unwrap();
    s.query(
        "CREATE TABLE t (id int PRIMARY KEY, w text, m text, j jsonb, js json, a int[], tv tsvector, r numrange, b bytea);
         CREATE INDEX t_e ON t (left(upper(m), 60), left(w, 40));
         CREATE STATISTICS t_s ON m, (left(w, 2000)), (id % 5) FROM t;
         INSERT INTO t SELECT g, CASE WHEN g % 7 > 0 THEN wide(g, 100) END, CASE g % 3 WHEN 0 THEN wide(g % 40, 90) ELSE 'm' || g % 11 END, jsonb_build_object('k', g % 4, 'w', wide(g % 9, g % 150)),
             json_build_object('w', wide(g, 80)), (SELECT array_agg((g * h) % 60) FROM generate_series(1, 700) h), to_tsvector('simple', 'a' || g % 5 || ' ' || wide(g % 3, 80)),
             numrange(g, g + 1), decode(wide(g, 5), 'hex') FROM generate_series(1, 1500) g;
         ALTER TABLE t ADD late text DEFAULT 'since then';
         CREATE TABLE p (x int, w text);
         CREATE TABLE c (w text, more int, x int);
         ALTER TABLE c INHERIT p;
         INSERT INTO p SELECT g, wide(g, 100) FROM generate_series(1, 300) g;
         INSERT INTO c SELECT wide(g % 20, 20 + g % 2 * 90), g, g FROM generate_series(1, 300) g;",
    )
    .unwrap();
    // (And of rows the transaction wrote itself.)
    s.query("BEGIN; UPDATE t SET w = wide(id % 6, 120) WHERE id % 50 = 0; UPDATE t SET m = NULL WHERE id > 1450").unwrap();
    with_rewrite_memory(mem, || s.query("ANALYZE t; ANALYZE p").unwrap());
    s.query("COMMIT").unwrap();
    let mut out = rows(&mut s, "SELECT tablename || '.' || attname, inherited, null_frac, avg_width, n_distinct, most_common_vals::text, most_common_freqs, histogram_bounds::text, correlation, most_common_elems::text, most_common_elem_freqs, elem_count_histogram FROM pg_stats WHERE schemaname = 'public' ORDER BY 1, 2");
    out.extend(rows(&mut s, "SELECT statistics_name, attnames, exprs, n_distinct::text, dependencies::text, most_common_vals::text, most_common_freqs FROM pg_stats_ext"));
    out.extend(rows(&mut s, "SELECT expr, null_frac, avg_width, n_distinct, most_common_vals::text, histogram_bounds::text FROM pg_stats_ext_exprs ORDER BY 1"));
    out
}

#[test]
fn a_sample_past_the_limit_gives_the_same_statistics() {
    let again = || SAMPLED_AGAIN.each_ref().map(|n| n.load(Relaxed));
    let before = again();
    let held = statistics(1 << 30);
    assert_eq!(again(), before, "a small sample was read again");
    assert!(held.len() > 15, "{held:#?}");
    let little = statistics(64 << 10);
    let after = again();
    assert!(after[0] > before[0] + 1000 && after[1] > before[1], "{before:?} {after:?}");
    for (a, b) in held.iter().zip(&little) {
        assert!(a == b, "held   {}\nlittle {}", &a[..a.len().min(700)], &b[..b.len().min(700)]);
    }
    assert_eq!(held.len(), little.len());
}

/// A value out of line that is too wide to be looked at has its width from its length, which is stored in UTF-8: in a database of another
/// encoding it is read for that. (18.6 counts a pointer.)
#[test]
fn a_wide_values_width_is_of_the_databases_encoding() {
    for (encoding, width) in [(6, [6004, 6004, 6006, 3004]), (8, [3004, 3004, 3006, 3004])] {
        let dir = tempfile::tempdir().unwrap();
        let mut locale = common::createdb_locale("LOCALE 'C'");
        locale.encoding = encoding;
        let mut s = common::engine_session_with(common::open_store(dir.path()), "encoded", locale);
        s.query("CREATE TABLE t (a text, b varchar, c json, d bytea)").unwrap();
        s.query("INSERT INTO t SELECT v, v, to_json(v), decode(repeat('e9', 3000), 'hex') FROM (SELECT repeat('é', 3000) v FROM generate_series(1, 9)) q; ANALYZE t").unwrap();
        assert_eq!(rows(&mut s, "SELECT avg_width FROM pg_stats WHERE tablename = 't' ORDER BY attname"), width.map(|w| format!("[Int4({w})]")), "encoding {encoding}");
    }
}
