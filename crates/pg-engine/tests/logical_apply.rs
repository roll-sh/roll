//! Logical replication between two engines in one process: the subscriber's native apply
//! (rows found by the replica identity, an index or the whole row; triggers by
//! session_replication_role; partition routing; conflicts and their statistics), streamed
//! transactions with rolled-back subtransactions, two-phase commit and disable_on_error. Checked against what PostgreSQL 18.6 subscribers do on the same
//! streams (HANDOFF "Logical replication").

#[path = "common/raw.rs"]
mod raw;

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::server::{AuthMethod, ServerOptions};
use pg_engine::session::Session;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn open(data: &Path, outbound: &[&str], settings: &[(&str, &str)]) -> Arc<Engine> {
    open_fsync(data, outbound, settings, false)
}

fn open_fsync(data: &Path, outbound: &[&str], settings: &[(&str, &str)], sync: bool) -> Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: data.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 1 << 20,
        sync,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: outbound.iter().map(|s| s.to_string()).collect(),
        max_prepared_transactions: 4,
        auth_files: Default::default(),
        settings: settings.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    })
    .unwrap()
}

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    r.last().unwrap().rows.iter().map(|r| format!("{r:?}")).collect()
}

/// `sql`'s rows on the subscriber once they equal `want` (the apply worker is asynchronous).
fn wait_for(s: &mut Session, sql: &str, want: &[String]) {
    let start = Instant::now();
    loop {
        let got = rows(s, sql);
        if got == want {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{sql}: {got:?}, want {want:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct Pair {
    _dirs: (tempfile::TempDir, tempfile::TempDir),
    _pub_engine: Arc<Engine>,
    _sub_engine: Arc<Engine>,
    p: Session,
    s: Session,
    port: u16,
}

fn pair() -> Pair {
    pair_with(&[])
}

/// A pair whose subscriber starts with `settings` (track_commit_timestamp, ...).
fn pair_with(settings: &[(&str, &str)]) -> Pair {
    pair_fsync(settings, false)
}

/// `pair_with`, the subscriber fsyncing its WAL (`sync`) or not.
fn pair_fsync(settings: &[(&str, &str)], sync: bool) -> Pair {
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let publisher = open(d1.path(), &[], &[("wal_level", "logical"), ("logical_decoding_work_mem", "64kB")]);
    let port = pg_engine::server::spawn(publisher.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust }).unwrap().port();
    let subscriber = open_fsync(d2.path(), &["127.0.0.1"], settings, sync);
    let p = publisher.connect(1, "postgres", "postgres", "t").unwrap();
    let s = subscriber.connect(1, "postgres", "postgres", "t").unwrap();
    Pair { _dirs: (d1, d2), _pub_engine: publisher, _sub_engine: subscriber, p, s, port }
}

impl Pair {
    fn both(&mut self, sql: &str) {
        rows(&mut self.p, sql);
        rows(&mut self.s, sql);
    }

    fn subscribe(&mut self, name: &str, publication: &str, opts: &str) {
        let sql = format!(
            "CREATE SUBSCRIPTION {name} CONNECTION 'host=127.0.0.1 port={} user=postgres dbname=postgres' PUBLICATION {publication} WITH ({opts})",
            self.port
        );
        rows(&mut self.s, &sql);
    }

    /// The same rows on both sides.
    fn same(&mut self, sql: &str) {
        let want = rows(&mut self.p, sql);
        wait_for(&mut self.s, sql, &want);
    }
}

#[test]
fn native_apply() {
    let mut x = pair();
    x.both("CREATE TABLE pk (id int PRIMARY KEY, v text, n int, big text)");
    x.both("CREATE TABLE full_noidx (a int, b text)");
    x.both("CREATE TABLE ri (a int NOT NULL, b int NOT NULL, c text)");
    x.both("CREATE UNIQUE INDEX ri_ab ON ri (a, b)");
    x.both("ALTER TABLE ri REPLICA IDENTITY USING INDEX ri_ab");
    rows(&mut x.p, "ALTER TABLE full_noidx REPLICA IDENTITY FULL");
    rows(&mut x.p, "CREATE TABLE part (id int PRIMARY KEY, v text)");
    rows(&mut x.s, "CREATE TABLE part (id int PRIMARY KEY, v text) PARTITION BY RANGE (id)");
    rows(&mut x.s, "CREATE TABLE part1 PARTITION OF part FOR VALUES FROM (MINVALUE) TO (1000)");
    rows(&mut x.s, "CREATE TABLE part2 PARTITION OF part FOR VALUES FROM (1000) TO (MAXVALUE)");
    // Triggers: an ordinary one doesn't fire in apply, ALWAYS and REPLICA ones do.
    rows(&mut x.s, "CREATE TABLE log (op text, id int, v text)");
    rows(
        &mut x.s,
        "CREATE FUNCTION logf() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         INSERT INTO public.log VALUES (TG_OP || ':' || TG_NAME, NEW.id, NEW.v); RETURN NEW; END $$",
    );
    rows(&mut x.s, "CREATE FUNCTION mark() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.v := NEW.v || '+r'; RETURN NEW; END $$");
    rows(&mut x.s, "CREATE TRIGGER t_plain AFTER INSERT ON pk FOR EACH ROW EXECUTE FUNCTION logf()");
    rows(&mut x.s, "CREATE TRIGGER t_always AFTER INSERT OR UPDATE ON pk FOR EACH ROW EXECUTE FUNCTION logf()");
    rows(&mut x.s, "ALTER TABLE pk ENABLE ALWAYS TRIGGER t_always");
    rows(&mut x.s, "CREATE TRIGGER t_replica BEFORE INSERT ON pk FOR EACH ROW EXECUTE FUNCTION mark()");
    rows(&mut x.s, "ALTER TABLE pk ENABLE REPLICA TRIGGER t_replica");
    rows(&mut x.p, "INSERT INTO pk SELECT g, 'v' || g, g, CASE WHEN g % 10 = 0 THEN repeat('x', 9000) END FROM generate_series(1, 50) g");
    rows(&mut x.p, "INSERT INTO full_noidx SELECT g % 10, 'b' || (g % 3) FROM generate_series(1, 40) g");
    rows(&mut x.p, "INSERT INTO ri SELECT g % 5, g, 'c' || g FROM generate_series(1, 30) g");
    rows(&mut x.p, "INSERT INTO part SELECT g * 10, 'p' || g FROM generate_series(1, 150) g");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE pk, full_noidx, ri, part");
    x.subscribe("s", "p", "copy_data = true");
    wait_for(&mut x.s, "SELECT count(*) FROM pg_subscription_rel WHERE srsubstate <> 'r'", &rows(&mut x.p, "SELECT 0::bigint"));
    rows(&mut x.p, "UPDATE pk SET n = n + 1000 WHERE id % 3 = 0");
    rows(&mut x.p, "UPDATE pk SET id = id + 10000 WHERE id % 7 = 0");
    rows(&mut x.p, "DELETE FROM pk WHERE id % 11 = 0");
    rows(&mut x.p, "INSERT INTO pk VALUES (500, 'new', 1, NULL)");
    rows(&mut x.p, "UPDATE full_noidx SET b = b || '!' WHERE a = 3");
    rows(&mut x.p, "DELETE FROM full_noidx WHERE a = 4");
    rows(&mut x.p, "UPDATE ri SET b = b + 1000 WHERE a = 1");
    rows(&mut x.p, "DELETE FROM ri WHERE a = 2");
    rows(&mut x.p, "UPDATE part SET v = 'moved', id = id + 100000 WHERE id BETWEEN 500 AND 700");
    // A big transaction, streamed, with a subtransaction rolled back in it.
    rows(&mut x.p, "BEGIN; INSERT INTO pk SELECT g, 's', g, NULL FROM generate_series(1001, 2000) g; SAVEPOINT a; \
                    INSERT INTO pk SELECT g, 'rb', g, NULL FROM generate_series(2001, 3000) g; ROLLBACK TO a; COMMIT");
    rows(&mut x.p, "BEGIN; INSERT INTO pk SELECT g, 'abort', g, NULL FROM generate_series(5001, 7000) g; ROLLBACK");
    // (The replica trigger's mark on the subscriber's rows: compared without it.)
    x.same("SELECT id, replace(v, '+r', ''), n, md5(big) FROM pk ORDER BY id");
    x.same("SELECT a, b, count(*) FROM full_noidx GROUP BY a, b ORDER BY a, b");
    x.same("SELECT * FROM ri ORDER BY a, b");
    x.same("SELECT * FROM part ORDER BY id");
    assert_eq!(rows(&mut x.s, "SELECT v FROM pk WHERE id = 500"), vec!["[Text(\"new+r\")]".to_string()]);
    assert_eq!(rows(&mut x.s, "SELECT count(*) FROM log WHERE op LIKE '%t_plain'"), vec!["[Int8(0)]".to_string()]);
    let ups = rows(&mut x.s, "SELECT count(*) FROM log WHERE op = 'UPDATE:t_always'");
    assert_ne!(ups, vec!["[Int8(0)]".to_string()]);
    assert_eq!(rows(&mut x.s, "SELECT count(*) FROM part2 WHERE v = 'moved'"), vec!["[Int8(21)]".to_string()]);
    wait_for(&mut x.p, "SELECT stream_txns > 0 FROM pg_stat_replication_slots", &["[Bool(true)]".to_string()]);
}

/// A change that waits for its table while a session of the subscriber alters it is applied to what the
/// table is then: the new index has its entries, the new column its default, the new trigger is fired.
#[test]
fn a_change_waits_for_ddl_on_the_subscriber() {
    let mut x = pair();
    x.both("CREATE TABLE a (id int PRIMARY KEY, v int, b text)");
    rows(&mut x.p, "CREATE TABLE q (id int PRIMARY KEY, v int, b text)");
    rows(&mut x.s, "CREATE TABLE q (id int PRIMARY KEY, v int, b text) PARTITION BY RANGE (id)");
    rows(&mut x.s, "CREATE TABLE q0 PARTITION OF q FOR VALUES FROM (0) TO (100)");
    rows(&mut x.s, "CREATE FUNCTION mark() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.b := NEW.b || '!'; RETURN NEW; END $$");
    rows(&mut x.p, "INSERT INTO a VALUES (1, 1, 'x'), (2, 2, 'y')");
    rows(&mut x.p, "INSERT INTO q VALUES (1, 1, 'x')");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE a, q");
    x.subscribe("s", "p", "copy_data = true");
    x.same("SELECT * FROM a ORDER BY id");
    x.same("SELECT * FROM q ORDER BY id");
    // (The worker has them open.)
    rows(&mut x.p, "UPDATE a SET v = 3 WHERE id = 1");
    rows(&mut x.p, "UPDATE q SET v = 3 WHERE id = 1");
    x.same("SELECT * FROM a ORDER BY id");
    x.same("SELECT * FROM q ORDER BY id");
    let mut other = x._sub_engine.connect(2, "postgres", "postgres", "t").unwrap();
    for (alters, t, change) in [("a", "a", "INSERT INTO a VALUES (3, 30, 'n')"), ("q0", "q", "INSERT INTO q VALUES (5, 50, 'n')")] {
        rows(&mut other, "BEGIN");
        rows(&mut other, &format!("CREATE INDEX {alters}_v ON {alters} (v)"));
        rows(&mut other, &format!("CREATE TRIGGER t BEFORE INSERT ON {alters} FOR EACH ROW EXECUTE FUNCTION mark()"));
        rows(&mut other, &format!("ALTER TABLE {alters} ENABLE ALWAYS TRIGGER t"));
        if t == "a" {
            rows(&mut other, "ALTER TABLE a ADD z int DEFAULT 7");
        }
        rows(&mut x.p, change);
        wait_for(&mut x.s, "SELECT count(*) FROM pg_locks WHERE NOT granted", &["[Int8(1)]".to_string()]);
        rows(&mut other, "COMMIT");
        wait_for(&mut x.s, &format!("SELECT b FROM {t} WHERE id IN (3, 5)"), &["[Text(\"n!\")]".to_string()]);
    }
    assert_eq!(rows(&mut x.s, "SELECT z FROM a WHERE id = 3"), ["[Int4(7)]"]);
    rows(&mut x.s, "SET enable_seqscan = off");
    rows(&mut x.s, "SET enable_bitmapscan = off");
    for (t, v) in [("a", 30), ("q0", 50)] {
        assert_eq!(rows(&mut x.s, &format!("SELECT v FROM {t} WHERE v = {v}")), [format!("[Int4({v})]")], "{t}");
    }
}

#[test]
fn conflicts_and_disable_on_error() {
    let mut x = pair();
    x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
    x.subscribe("s", "p", "copy_data = false, disable_on_error = true");
    rows(&mut x.p, "INSERT INTO t VALUES (1, 'a'), (2, 'b')");
    x.same("SELECT * FROM t ORDER BY id");
    rows(&mut x.s, "DELETE FROM t WHERE id = 1; INSERT INTO t VALUES (3, 'local')");
    rows(&mut x.p, "UPDATE t SET v = 'u' WHERE id = 1");
    rows(&mut x.p, "DELETE FROM t WHERE id = 1");
    rows(&mut x.p, "INSERT INTO t VALUES (3, 'remote')");
    rows(&mut x.p, "INSERT INTO t VALUES (4, 'after')");
    // The duplicate key is an insert_exists conflict: the error disables the subscription.
    wait_for(&mut x.s, "SELECT subenabled FROM pg_subscription", &["[Bool(false)]".to_string()]);
    wait_for(
        &mut x.s,
        "SELECT apply_error_count, confl_insert_exists, confl_update_missing, confl_delete_missing FROM pg_stat_subscription_stats",
        &["[Int8(1), Int8(1), Int8(1), Int8(1)]".to_string()],
    );
    // The local row out of the way, enabled again: the rest applies.
    rows(&mut x.s, "DELETE FROM t WHERE id = 3");
    rows(&mut x.s, "ALTER SUBSCRIPTION s ENABLE");
    x.same("SELECT * FROM t ORDER BY id");
}

/// As PostgreSQL 18.6: such a row is an error, sent nowhere.
#[test]
fn a_row_of_a_foreign_partition_is_refused() {
    let mut x = pair();
    rows(&mut x.p, "CREATE TABLE p (i int PRIMARY KEY, v int); CREATE TABLE b (i int, v int); CREATE PUBLICATION pb FOR TABLE p");
    let port = x.port;
    rows(&mut x.s, "CREATE EXTENSION postgres_fdw");
    rows(&mut x.s, &format!("CREATE SERVER s FOREIGN DATA WRAPPER postgres_fdw OPTIONS (host '127.0.0.1', port '{port}', dbname 'postgres')"));
    rows(&mut x.s, "CREATE USER MAPPING FOR PUBLIC SERVER s OPTIONS (user 'postgres')");
    rows(&mut x.s, "CREATE TABLE p (i int, v int) PARTITION BY LIST (v)");
    rows(&mut x.s, "CREATE FOREIGN TABLE p1 PARTITION OF p FOR VALUES IN (1) SERVER s OPTIONS (table_name 'b', batch_size '10')");
    rows(&mut x.s, "CREATE TABLE p2 PARTITION OF p FOR VALUES IN (2)");
    x.subscribe("s", "pb", "copy_data = false, disable_on_error = true");
    rows(&mut x.p, "INSERT INTO p VALUES (1, 2)");
    wait_for(&mut x.s, "SELECT i FROM p2", &["[Int4(1)]".to_string()]);
    rows(&mut x.p, "INSERT INTO p VALUES (2, 1)");
    wait_for(&mut x.s, "SELECT subenabled FROM pg_subscription", &["[Bool(false)]".to_string()]);
    assert_eq!(rows(&mut x.p, "SELECT * FROM b"), Vec::<String>::new());
}

#[test]
fn two_phase() {
    let mut x = pair();
    x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
    x.subscribe("s", "p", "copy_data = false, two_phase = true");
    wait_for(&mut x.s, "SELECT subtwophasestate FROM pg_subscription", &["[Char(101)]".to_string()]);
    rows(&mut x.p, "BEGIN; INSERT INTO t VALUES (1, 'a'); PREPARE TRANSACTION 'g1'");
    wait_for(&mut x.s, "SELECT count(*) FROM pg_prepared_xacts", &["[Int8(1)]".to_string()]);
    assert_eq!(rows(&mut x.s, "SELECT count(*) FROM t"), vec!["[Int8(0)]".to_string()]);
    rows(&mut x.p, "COMMIT PREPARED 'g1'");
    rows(&mut x.p, "BEGIN; INSERT INTO t SELECT g, 'big' FROM generate_series(10, 3000) g; PREPARE TRANSACTION 'g2'");
    wait_for(&mut x.s, "SELECT count(*) FROM pg_prepared_xacts", &["[Int8(1)]".to_string()]);
    rows(&mut x.p, "ROLLBACK PREPARED 'g2'");
    rows(&mut x.p, "INSERT INTO t VALUES (2, 'b')");
    x.same("SELECT * FROM t ORDER BY id");
    wait_for(&mut x.s, "SELECT count(*) FROM pg_prepared_xacts", &["[Int8(0)]".to_string()]);
}

/// binary = true: the initial copy in binary COPY format and the stream's values in their
/// types' send formats, both ways of every common type.
#[test]
fn binary_transfer() {
    let mut x = pair();
    let ddl = "CREATE TABLE b (id int PRIMARY KEY, n numeric(10,2), t text, ts timestamptz, j jsonb, a int[], \
               by bytea, u uuid, f float8, vc varchar(5), iv interval, d date, bo bool, big bigint, tt text)";
    x.both(ddl);
    let ins = |lo: i32, hi: i32| {
        format!(
            "INSERT INTO b SELECT g, g * 1.25, 't' || g, '2026-01-01 00:00:00+00'::timestamptz + g * interval '1 hour', \
             jsonb_build_object('k', g, 'a', ARRAY[g, -g]), ARRAY[g, NULL, g + 1], decode(md5(g::text), 'hex'), \
             md5(g::text)::uuid, g / 7.0, left('v' || g, 5), g * interval '1 day 3 sec', DATE '2000-01-01' + g, g % 2 = 0, \
             g::bigint << 40, CASE WHEN g % 10 = 0 THEN repeat('x', 5000) END FROM generate_series({lo}, {hi}) g"
        )
    };
    rows(&mut x.p, &ins(1, 300));
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE b");
    x.subscribe("s", "p", "copy_data = true, binary = true");
    wait_for(&mut x.s, "SELECT count(*) FROM pg_subscription_rel WHERE srsubstate <> 'r'", &rows(&mut x.p, "SELECT 0::bigint"));
    rows(&mut x.p, &ins(301, 400));
    rows(&mut x.p, "UPDATE b SET n = -n, j = j || '{\"u\": true}', f = 'NaN' WHERE id % 3 = 0");
    rows(&mut x.p, "UPDATE b SET id = id + 1000, a = NULL WHERE id % 7 = 0");
    rows(&mut x.p, "DELETE FROM b WHERE id % 11 = 0");
    x.same("SELECT id, n, t, ts, j, a, by, u, f, vc, iv, d, bo, big, md5(tt) FROM b ORDER BY id");
}

/// track_commit_timestamp on the subscriber: applied rows carry the remote commit time and
/// the subscription's origin; changing a row changed locally logs update_origin_differs /
/// delete_origin_differs (and applies).
#[test]
fn commit_timestamps_and_origin_differs() {
    let mut x = pair_with(&[("track_commit_timestamp", "on")]);
    x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
    x.subscribe("s", "p", "copy_data = false");
    rows(&mut x.p, "INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c')");
    x.same("SELECT * FROM t ORDER BY id");
    let origin = rows(&mut x.s, "SELECT roident FROM pg_replication_origin");
    assert_eq!(rows(&mut x.s, "SELECT (pg_xact_commit_timestamp_origin(xmin)).roident FROM t WHERE id = 3"), origin);
    assert_eq!(
        rows(&mut x.s, "SELECT pg_xact_commit_timestamp(xmin) IS NOT NULL, (pg_last_committed_xact()).xid IS NOT NULL FROM t WHERE id = 1"),
        vec!["[Bool(true), Bool(true)]".to_string()]
    );
    rows(&mut x.s, "UPDATE t SET v = 'local' WHERE id IN (1, 2)");
    assert_eq!(
        rows(&mut x.s, "SELECT (pg_xact_commit_timestamp_origin(xmin)).roident FROM t WHERE id = 1"),
        vec!["[Oid(0)]".to_string()]
    );
    rows(&mut x.p, "UPDATE t SET v = 'remote' WHERE id = 1");
    rows(&mut x.p, "DELETE FROM t WHERE id = 2");
    rows(&mut x.p, "UPDATE t SET v = 'same' WHERE id = 3");
    x.same("SELECT * FROM t ORDER BY id");
    wait_for(
        &mut x.s,
        "SELECT confl_update_origin_differs, confl_delete_origin_differs FROM pg_stat_subscription_stats",
        &["[Int8(1), Int8(1)]".to_string()],
    );
    let e = x.s.query("SELECT pg_xact_commit_timestamp('0'::xid)").unwrap_err();
    assert_eq!(e.message.as_str(), "cannot retrieve commit timestamp for transaction 0");
    assert_eq!(rows(&mut x.s, "SELECT pg_xact_commit_timestamp('2'::xid)"), vec!["[Null]".to_string()]);
    // Off (the publisher): normal ids are an error, the special ones still answer.
    let e = x.p.query("SELECT pg_last_committed_xact()").unwrap_err();
    assert_eq!(e.message.as_str(), "could not get commit timestamp data");
    assert_eq!(rows(&mut x.p, "SELECT pg_xact_commit_timestamp('1'::xid)"), vec!["[Null]".to_string()]);
}

/// run_as_owner = false: changes run as the table's owner (triggers see it as current_user);
/// the target's privileges and row-level security are checked (TargetPrivilegesCheck).
#[test]
fn run_as_owner_and_privileges() {
    let mut x = pair();
    x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
    x.both("CREATE TABLE r (id int PRIMARY KEY, v text)");
    rows(&mut x.s, "CREATE ROLE app; ALTER TABLE t OWNER TO app; ALTER TABLE r OWNER TO app");
    // (A role stored for the database doesn't stop the workers, and isn't whom they act as.)
    rows(&mut x.s, "CREATE ROLE stored; ALTER DATABASE postgres SET role = 'stored'");
    rows(&mut x.s, "CREATE TABLE who (u text)");
    rows(&mut x.s, "GRANT INSERT ON who TO app");
    rows(
        &mut x.s,
        "CREATE FUNCTION whof() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         INSERT INTO public.who VALUES (current_user); RETURN NEW; END $$",
    );
    rows(&mut x.s, "CREATE TRIGGER tw AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION whof()");
    rows(&mut x.s, "ALTER TABLE t ENABLE ALWAYS TRIGGER tw");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
    rows(&mut x.p, "CREATE PUBLICATION pr FOR TABLE r");
    x.subscribe("s", "p", "copy_data = false");
    rows(&mut x.p, "INSERT INTO t VALUES (1, 'a')");
    x.same("SELECT * FROM t ORDER BY id");
    assert_eq!(rows(&mut x.s, "SELECT u FROM who"), vec!["[Text(\"app\")]".to_string()]);
    // A parameter change applies from the next remote transaction on
    // (maybe_reread_subscription: the worker starts again before applying it).
    rows(&mut x.s, "ALTER SUBSCRIPTION s SET (run_as_owner = true)");
    rows(&mut x.p, "INSERT INTO t VALUES (2, 'b')");
    x.same("SELECT * FROM t ORDER BY id");
    assert_eq!(
        rows(&mut x.s, "SELECT u FROM who ORDER BY u"),
        vec!["[Text(\"app\")]".to_string(), "[Text(\"postgres\")]".to_string()]
    );
    // Row-level security the owner is subject to: apply refuses the table.
    rows(&mut x.s, "ALTER TABLE r ENABLE ROW LEVEL SECURITY; ALTER TABLE r FORCE ROW LEVEL SECURITY");
    x.subscribe("sr", "pr", "copy_data = false");
    rows(&mut x.p, "INSERT INTO r VALUES (1, 'a')");
    wait_for(
        &mut x.s,
        "SELECT apply_error_count > 0 FROM pg_stat_subscription_stats WHERE subname = 'sr'",
        &["[Bool(true)]".to_string()],
    );
    assert_eq!(rows(&mut x.s, "SELECT count(*) FROM r"), vec!["[Int8(0)]".to_string()]);
    rows(&mut x.s, "ALTER TABLE r NO FORCE ROW LEVEL SECURITY");
    x.same("SELECT * FROM r ORDER BY id");
    // A default and a generated column only the subscriber has call a function: the table's owner needs EXECUTE on it.
    rows(&mut x.p, "CREATE TABLE d (id int PRIMARY KEY); CREATE PUBLICATION pd FOR TABLE d");
    rows(&mut x.s, "CREATE FUNCTION made(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT $1 + 1'");
    rows(&mut x.s, "CREATE TABLE d (id int PRIMARY KEY, a int DEFAULT made(6), b int GENERATED ALWAYS AS (made(id)) STORED)");
    rows(&mut x.s, "ALTER TABLE d OWNER TO app; REVOKE EXECUTE ON FUNCTION made FROM PUBLIC");
    x.subscribe("sd", "pd", "copy_data = false");
    rows(&mut x.p, "INSERT INTO d VALUES (1)");
    wait_for(
        &mut x.s,
        "SELECT apply_error_count > 0 FROM pg_stat_subscription_stats WHERE subname = 'sd'",
        &["[Bool(true)]".to_string()],
    );
    assert_eq!(rows(&mut x.s, "SELECT count(*) FROM d"), vec!["[Int8(0)]".to_string()]);
    rows(&mut x.s, "GRANT EXECUTE ON FUNCTION made TO app");
    wait_for(&mut x.s, "SELECT * FROM d", &["[Int4(1), Int4(7), Int4(2)]".to_string()]);
}

/// Publication row filters and column lists end to end: the initial copy takes only the rows
/// the filters pass (through COPY (SELECT ...)) and the listed columns, the stream likewise. A
/// search path that finds somebody's own `=` and `%` first changes neither.
#[test]
fn row_filters_and_column_lists() {
    let mut x = pair();
    x.both("CREATE TABLE f (id int PRIMARY KEY, v text, secret text, n int)");
    rows(&mut x.p, "INSERT INTO f SELECT g, 'v' || g, 's' || g, g FROM generate_series(1, 100) g");
    rows(&mut x.p, "CREATE PUBLICATION pf FOR TABLE f (id, v, n) WHERE (id % 2 = 0)");
    for sql in [
        "CREATE SCHEMA evil",
        "CREATE FUNCTION evil.yes(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT true'",
        "CREATE FUNCTION evil.zero(int, int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 0'",
        "CREATE OPERATOR evil.= (FUNCTION = evil.yes, LEFTARG = int, RIGHTARG = int)",
        "CREATE OPERATOR evil.% (FUNCTION = evil.zero, LEFTARG = int, RIGHTARG = int)",
        "ALTER ROLE postgres SET search_path = evil, pg_catalog, public",
    ] {
        rows(&mut x.p, sql);
    }
    rows(&mut x.p, "SELECT 'init' FROM pg_create_logical_replication_slot('sql', 'pgoutput')");
    x.subscribe("s", "pf", "copy_data = true");
    wait_for(&mut x.s, "SELECT count(*) FROM pg_subscription_rel WHERE srsubstate <> 'r'", &rows(&mut x.p, "SELECT 0::bigint"));
    rows(&mut x.p, "INSERT INTO f VALUES (101, 'odd', 'x', 101), (102, 'even', 'x', 102)");
    rows(&mut x.p, "UPDATE f SET v = v || '!', n = n + 1 WHERE id IN (3, 4)");
    rows(&mut x.p, "DELETE FROM f WHERE id IN (6, 7)");
    x.same("SELECT id, v, NULL::text, n FROM f WHERE id % 2 = 0 ORDER BY id");
    assert_eq!(rows(&mut x.s, "SELECT count(*) FROM f WHERE id % 2 = 1 OR secret IS NOT NULL"), vec!["[Int8(0)]".to_string()]);
    // (The SQL functions decode in the session, whose path this is: a transaction with the insert
    // of 102, one with the update of 4, one with the delete of 6.)
    rows(&mut x.p, "SET search_path = evil, pg_catalog, public");
    let kinds = "SELECT string_agg(chr(get_byte(data, 0)), '' ORDER BY n) FROM pg_logical_slot_peek_binary_changes('sql', NULL, NULL, \
                 'proto_version', '1', 'publication_names', 'pf') WITH ORDINALITY AS c(lsn, xid, data, n)";
    assert_eq!(rows(&mut x.p, kinds), vec!["[Text(\"BRICBUCBDC\")]".to_string()]);
}

/// streaming = parallel: streamed transactions go to a parallel apply worker (its
/// pg_stat_subscription row, a savepoint rolled back, an aborted transaction, a streamed
/// PREPARE), and with debug_logical_replication_streaming = immediate the leader serializes
/// them to a file the worker applies at their end.
#[test]
fn parallel_apply() {
    for immediate in [false, true] {
        let settings: &[(&str, &str)] =
            if immediate { &[("debug_logical_replication_streaming", "immediate")] } else { &[] };
        let mut x = pair_with(settings);
        x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
        rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
        x.subscribe("s", "p", "copy_data = false, streaming = parallel, two_phase = true");
        wait_for(&mut x.s, "SELECT subtwophasestate FROM pg_subscription", &["[Char(101)]".to_string()]);
        rows(&mut x.p, "INSERT INTO t VALUES (0, 'small')");
        rows(
            &mut x.p,
            "BEGIN; INSERT INTO t SELECT g, 's' FROM generate_series(1, 2000) g; SAVEPOINT a; \
             INSERT INTO t SELECT g, 'rb' FROM generate_series(2001, 3000) g; ROLLBACK TO a; \
             UPDATE t SET v = 'u' WHERE id % 7 = 0; COMMIT",
        );
        rows(&mut x.p, "BEGIN; INSERT INTO t SELECT g, 'abort' FROM generate_series(5001, 7000) g; ROLLBACK");
        rows(&mut x.p, "INSERT INTO t VALUES (9000, 'after')");
        x.same("SELECT id, v FROM t ORDER BY id");
        // The worker stays in the pool (max_parallel_apply_workers_per_subscription = 2),
        // unless its transaction was serialized (pa_free_worker stops it then).
        let mut want = vec!["[Text(\"apply\"), Null, Bool(true), Bool(false)]".to_string()];
        if !immediate {
            want.push("[Text(\"parallel apply\"), Bool(true), Bool(true), Bool(true)]".to_string());
        }
        wait_for(
            &mut x.s,
            "SELECT worker_type, leader_pid = (SELECT pid FROM pg_stat_subscription WHERE worker_type = 'apply'), \
             relid IS NULL, received_lsn IS NULL FROM pg_stat_subscription ORDER BY worker_type",
            &want,
        );
        rows(&mut x.p, "BEGIN; INSERT INTO t SELECT g, 'p' FROM generate_series(10001, 12000) g; PREPARE TRANSACTION 'g1'");
        wait_for(&mut x.s, "SELECT count(*) FROM pg_prepared_xacts", &["[Int8(1)]".to_string()]);
        rows(&mut x.p, "COMMIT PREPARED 'g1'");
        x.same("SELECT count(*), sum(id) FROM t");
        wait_for(&mut x.s, "SELECT count(*) FROM pg_prepared_xacts", &["[Int8(0)]".to_string()]);
        rows(&mut x.s, "DROP SUBSCRIPTION s");
    }
}

/// synchronous_commit = off (a subscription's default): applied transactions commit without
/// waiting for the WAL fsync, and the publisher hears them flushed only once they are
/// durable (send_feedback's get_flush_position), so a crash before that resends them.
#[test]
fn asynchronous_apply_confirms_durable_only() {
    let mut x = pair_fsync(&[("wal_writer_delay", "10s")], true);
    x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
    x.subscribe("s", "p", "copy_data = false");
    let flushed = "SELECT confirmed_flush_lsn >= pg_current_wal_lsn() FROM pg_replication_slots WHERE slot_name = 's'";
    rows(&mut x.p, "INSERT INTO t VALUES (0, 'warm-up')");
    x.same("SELECT * FROM t ORDER BY id");
    // A synchronous commit flushes what came before; then the WAL writer finds nothing left
    // and stops, so the next asynchronous commit waits its whole wal_writer_delay.
    rows(&mut x.s, "CREATE TABLE local_only ()");
    let yes = rows(&mut x.p, "SELECT true");
    wait_for(&mut x.p, flushed, &yes);
    std::thread::sleep(Duration::from_millis(10_500));
    rows(&mut x.p, "INSERT INTO t SELECT g, 'v' || g FROM generate_series(1, 100) g");
    x.same("SELECT count(*) FROM t");
    // Applied and visible, not yet durable: not confirmed.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(rows(&mut x.p, flushed), rows(&mut x.p, "SELECT false"));
    // Another synchronous commit makes it durable: confirmed at once.
    rows(&mut x.s, "DROP TABLE local_only");
    let start = Instant::now();
    let yes = rows(&mut x.p, "SELECT true");
    wait_for(&mut x.p, flushed, &yes);
    assert!(start.elapsed() < Duration::from_secs(5), "confirmed after {:?}", start.elapsed());
}

/// Walsenders of one database decode each transaction once between them (`decode::Shared`),
/// and each still sends exactly its own output: a row-filtered publication, a column list,
/// binary and text transfer, and test_decoding through the SQL functions, read at once.
#[test]
fn shared_decoding_keeps_each_output() {
    let mut x = pair();
    let ddl = "CREATE TABLE t (id int PRIMARY KEY, a int, b text)";
    x.both(ddl);
    rows(&mut x.s, "CREATE DATABASE d2");
    rows(&mut x.s, "CREATE DATABASE d3");
    let mut s2 = x._sub_engine.connect(2, "d2", "postgres", "t").unwrap();
    let mut s3 = x._sub_engine.connect(3, "d3", "postgres", "t").unwrap();
    rows(&mut s2, ddl);
    rows(&mut s3, ddl);
    rows(&mut x.p, "CREATE PUBLICATION p_all FOR TABLE t");
    rows(&mut x.p, "CREATE PUBLICATION p_even FOR TABLE t WHERE (id % 2 = 0)");
    rows(&mut x.p, "CREATE PUBLICATION p_cols FOR TABLE t (id, a)");
    rows(&mut x.p, "SELECT 'init' FROM pg_create_logical_replication_slot('td', 'test_decoding')");
    x.subscribe("s_all", "p_all", "copy_data = false, binary = true");
    let conn = format!("host=127.0.0.1 port={} user=postgres dbname=postgres", x.port);
    rows(&mut s2, &format!("CREATE SUBSCRIPTION s_even CONNECTION '{conn}' PUBLICATION p_even WITH (copy_data = false)"));
    rows(&mut s3, &format!("CREATE SUBSCRIPTION s_cols CONNECTION '{conn}' PUBLICATION p_cols WITH (copy_data = false)"));
    wait_for(&mut x.p, "SELECT count(*) FROM pg_stat_replication", &["[Int8(3)]".to_string()]);
    for i in 0..60 {
        rows(&mut x.p, &format!("INSERT INTO t SELECT g, g * 3, 'b' || g FROM generate_series({}, {}) g", i * 10, i * 10 + 9));
        if i % 5 == 4 {
            rows(&mut x.p, &format!("UPDATE t SET a = a + 1, b = b || 'u' WHERE id % 3 = {}", i % 3));
        }
        if i % 7 == 6 {
            rows(&mut x.p, &format!("DELETE FROM t WHERE id % 11 = {}", i % 11));
        }
    }
    x.same("SELECT * FROM t ORDER BY id");
    let even = rows(&mut x.p, "SELECT * FROM t WHERE id % 2 = 0 ORDER BY id");
    wait_for(&mut s2, "SELECT * FROM t ORDER BY id", &even);
    let cols = rows(&mut x.p, "SELECT id, a, true FROM t ORDER BY id");
    wait_for(&mut s3, "SELECT id, a, b IS NULL FROM t ORDER BY id", &cols);
    let td = rows(
        &mut x.p,
        "SELECT count(*) FILTER (WHERE data LIKE 'table public.t: INSERT:%'), \
         count(*) FILTER (WHERE data LIKE 'table public.t: DELETE:%') FROM pg_logical_slot_peek_changes('td', NULL, NULL)",
    );
    assert_eq!(td, rows(&mut x.p, "SELECT 600::bigint, 600 - count(*) FROM t"));
    rows(&mut s2, "DROP SUBSCRIPTION s_even");
    rows(&mut s3, "DROP SUBSCRIPTION s_cols");
}

/// Table synchronization (tablesync.c): the leader keeps applying while a table is copied
/// (here held up by a lock), the worker catches up on its own permanent slot, which it
/// drops when done; a copy that fails leaves its slot, which the retry drops first.
#[test]
fn table_sync_catches_up_on_its_own_slot() {
    let mut x = pair();
    x.both("CREATE TABLE a (id int PRIMARY KEY, v text)");
    x.both("CREATE TABLE b (id int PRIMARY KEY, v text)");
    x.both("CREATE TABLE c (id int PRIMARY KEY, v text)");
    rows(&mut x.s, "ALTER TABLE c ADD CONSTRAINT small CHECK (id < 100)");
    rows(&mut x.p, "INSERT INTO a SELECT g, 'a' FROM generate_series(1, 50) g");
    rows(&mut x.p, "INSERT INTO b SELECT g, 'b' FROM generate_series(1, 500) g");
    rows(&mut x.p, "INSERT INTO c SELECT g, 'c' FROM generate_series(1, 200) g");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE a, b, c");
    let mut locker = x._sub_engine.connect(9, "postgres", "postgres", "t").unwrap();
    rows(&mut locker, "BEGIN; LOCK TABLE b IN ACCESS EXCLUSIVE MODE");
    x.subscribe("s", "p", "copy_data = true");
    let ready_a = "SELECT srsubstate FROM pg_subscription_rel WHERE srrelid = 'a'::regclass";
    wait_for(&mut x.s, ready_a, &["[Char(114)]".to_string()]);
    // b's copy waits for the lock, c's fails again and again: the leader applies a's rows.
    rows(&mut x.p, "INSERT INTO a VALUES (100, 'while b copies')");
    rows(&mut x.p, "INSERT INTO b VALUES (1000, 'while b copies')");
    x.same("SELECT * FROM a ORDER BY id");
    let sync_slots = "SELECT count(*) FILTER (WHERE temporary), count(*) FILTER (WHERE NOT temporary) \
                      FROM pg_replication_slots WHERE slot_name LIKE 'pg\\_%\\_sync\\_%'";
    // (b's slot, and c's left by its failed copy: permanent.)
    wait_for(&mut x.p, sync_slots, &["[Int8(0), Int8(2)]".to_string()]);
    rows(&mut locker, "COMMIT");
    rows(&mut x.s, "ALTER TABLE c DROP CONSTRAINT small");
    rows(&mut x.p, "UPDATE c SET v = 'after' WHERE id % 10 = 0");
    let all_ready = "SELECT count(*) FROM pg_subscription_rel WHERE srsubstate <> 'r'";
    wait_for(&mut x.s, all_ready, &["[Int8(0)]".to_string()]);
    for t in ["a", "b", "c"] {
        x.same(&format!("SELECT * FROM {t} ORDER BY id"));
    }
    wait_for(&mut x.p, sync_slots, &["[Int8(0), Int8(0)]".to_string()]);
    rows(&mut x.p, "INSERT INTO b VALUES (2000, 'ready')");
    x.same("SELECT * FROM b ORDER BY id");
    // A refresh removing a table being copied stops its worker and drops its slot.
    x.both("CREATE TABLE d (id int PRIMARY KEY)");
    rows(&mut x.p, "INSERT INTO d SELECT generate_series(1, 10)");
    rows(&mut locker, "BEGIN; LOCK TABLE d IN ACCESS EXCLUSIVE MODE");
    rows(&mut x.p, "ALTER PUBLICATION p ADD TABLE d");
    rows(&mut x.s, "ALTER SUBSCRIPTION s REFRESH PUBLICATION");
    wait_for(&mut x.p, sync_slots, &["[Int8(0), Int8(1)]".to_string()]);
    rows(&mut x.p, "ALTER PUBLICATION p DROP TABLE d");
    rows(&mut x.s, "ALTER SUBSCRIPTION s REFRESH PUBLICATION");
    rows(&mut locker, "COMMIT");
    assert_eq!(rows(&mut x.p, sync_slots), vec!["[Int8(0), Int8(0)]".to_string()]);
    assert_eq!(rows(&mut x.s, "SELECT count(*) FROM pg_subscription_rel"), vec!["[Int8(3)]".to_string()]);
    assert_eq!(rows(&mut x.s, "SELECT count(*) FROM d"), vec!["[Int8(0)]".to_string()]);
}

/// log_temp_files and pg_stat_database's temp_files / temp_bytes for the subscriber's
/// changes files of streamed transactions (checked against PostgreSQL 18.6): the apply
/// worker's spool (streaming = on) and the leader's file of a partially serialized
/// transaction (streaming = parallel, debug_logical_replication_streaming = immediate),
/// each reported when it is deleted at the transaction's end, with its message's CONTEXT.
#[test]
fn changes_files_logged() {
    static LOG: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    pg_engine::log::set_sink(Some(Arc::new(|s: &str| LOG.lock().unwrap().push_str(s))));
    for (stream, settings) in [
        ("on", &[("log_temp_files", "0")][..]),
        ("parallel", &[("log_temp_files", "0"), ("debug_logical_replication_streaming", "immediate")][..]),
    ] {
        let mut x = pair_with(settings);
        x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
        rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
        x.subscribe("s", "p", &format!("copy_data = false, streaming = {stream}"));
        rows(&mut x.p, "INSERT INTO t SELECT g, 's' FROM generate_series(1, 2000) g");
        x.same("SELECT count(*) FROM t");
        let sub = rows(&mut x.s, "SELECT oid FROM pg_subscription")[0].clone();
        let sub: String = sub.chars().filter(char::is_ascii_digit).collect();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !LOG.lock().unwrap().contains("LOG:  temporary file: path") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let log = LOG.lock().unwrap().clone();
        let line = log
            .lines()
            .position(|l| l.contains("LOG:  temporary file: path \"base/pgsql_tmp/pgsql_tmp") && l.contains(&format!(".0.fileset/{sub}-")))
            .unwrap_or_else(|| panic!("no changes file line for {sub} in {log}"));
        let lines: Vec<&str> = log.lines().collect();
        assert!(lines[line].contains(".changes.0\", size "), "{}", lines[line]);
        assert!(
            lines[line + 1].contains(&format!("CONTEXT:  processing remote data for replication origin \"pg_{sub}\" during message type \"STREAM COMMIT\" in transaction ")),
            "{}",
            lines[line + 1]
        );
        wait_for(
            &mut x.s,
            "SELECT temp_files > 0 AND temp_bytes > 0 FROM pg_stat_database WHERE datname = current_database()",
            &["[Bool(true)]".to_string()],
        );
        rows(&mut x.s, "DROP SUBSCRIPTION s");
        LOG.lock().unwrap().clear();
    }
    pg_engine::log::set_sink(None);
}

/// A rolled-back subtransaction's changes stay in the change stream (as PostgreSQL's WAL keeps
/// them): a transaction outgrowing logical_decoding_work_mem streams what it decoded before
/// the abort, then "aborting streamed (sub)transaction" (stream.sql, twophase_stream.sql);
/// non-streamed replay leaves them out; subscribers (streaming = on and parallel) drop them.
#[test]
fn aborted_subtransactions_stream() {
    let mut x = pair();
    x.both("CREATE TABLE st (data text)");
    x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
    let changes = |x: &mut Pair, opts: &str| -> Vec<String> {
        let sql = format!(
            "SELECT data FROM pg_logical_slot_get_changes('td', NULL, NULL, 'include-xids', '0', 'skip-empty-xacts', '1'{opts})"
        );
        rows(&mut x.p, &sql)
    };
    let text = |s: &str| format!("[Text({s:?})]");
    rows(&mut x.p, "SELECT 'init' FROM pg_create_logical_replication_slot('td', 'test_decoding')");
    let body = "BEGIN; SAVEPOINT s1; SELECT pg_logical_emit_message(true, 'test', repeat('a', 50)); \
                INSERT INTO st SELECT repeat('a', 2000) || g FROM generate_series(1, 35) g; TRUNCATE st; \
                ROLLBACK TO s1; INSERT INTO st SELECT repeat('a', 10) || g FROM generate_series(1, 20) g; COMMIT";
    rows(&mut x.p, body);
    let got = changes(&mut x, ", 'stream-changes', '1'");
    let mut want = vec![
        "opening a streamed block for transaction",
        "streaming message: transactional: 1 prefix: test, sz: 50",
        "closing a streamed block for transaction",
        "aborting streamed (sub)transaction",
        "opening a streamed block for transaction",
    ];
    want.extend(std::iter::repeat_n("streaming change for transaction", 20));
    want.extend(["closing a streamed block for transaction", "committing streamed transaction"]);
    assert_eq!(got, want.iter().map(|s| text(s)).collect::<Vec<_>>());
    // Not streamed: the rolled-back rows aren't decoded.
    rows(&mut x.p, body);
    let got = changes(&mut x, "");
    assert_eq!(got.len(), 22, "{got:?}");
    assert!(got[1..21].iter().all(|r| r.starts_with("[Text(\"table public.st: INSERT: data[text]:'aaaaaaaaaa")), "{got:?}");
    // A relation looked up before streams its rolled-back rows, then aborts them.
    rows(&mut x.p, "INSERT INTO st VALUES ('x')");
    rows(
        &mut x.p,
        "BEGIN; INSERT INTO st VALUES ('y'); SAVEPOINT a; INSERT INTO st SELECT (SELECT string_agg(md5((g * 100 + i)::text), '') FROM generate_series(1, 55) i) \
         FROM generate_series(1, 40) g; \
         ROLLBACK TO a; COMMIT",
    );
    let got = changes(&mut x, ", 'stream-changes', '1'");
    assert_eq!(got.iter().filter(|r| **r == text("aborting streamed (sub)transaction")).count(), 1, "{got:?}");
    assert_eq!(got.last(), Some(&text("committing streamed transaction")), "{got:?}");
    rows(&mut x.p, "SELECT pg_drop_replication_slot('td')");

    // Subscribers drop what the abort covers: nested savepoints, a released one rolled back
    // with its parent, an exception block.
    for streaming in ["on", "parallel"] {
        x.subscribe(&format!("s_{streaming}"), "p", &format!("copy_data = false, streaming = {streaming}"));
        rows(&mut x.p, "INSERT INTO t VALUES (0, 'first')");
        x.same("SELECT count(*) FROM t");
        rows(
            &mut x.p,
            "BEGIN; INSERT INTO t SELECT g, 'top' FROM generate_series(1, 500) g; \
             SAVEPOINT a; INSERT INTO t SELECT g, 'a' FROM generate_series(501, 1500) g; \
             SAVEPOINT b; UPDATE t SET v = 'b' WHERE id < 300; RELEASE b; ROLLBACK TO a; \
             SAVEPOINT c; DELETE FROM t WHERE id % 5 = 0; SAVEPOINT d; INSERT INTO t SELECT g, 'd' FROM generate_series(2001, 3000) g; \
             ROLLBACK TO d; RELEASE c; UPDATE t SET v = 'after' WHERE id % 7 = 0; COMMIT",
        );
        rows(
            &mut x.p,
            "DO $$ BEGIN INSERT INTO t SELECT g, 'do' FROM generate_series(4001, 4500) g; \
             BEGIN INSERT INTO t SELECT g, 'x' FROM generate_series(5001, 6000) g; PERFORM 1 / 0; \
             EXCEPTION WHEN division_by_zero THEN NULL; END; END $$",
        );
        x.same("SELECT id, v FROM t ORDER BY id");
        rows(&mut x.s, &format!("DROP SUBSCRIPTION s_{streaming}"));
        x.both("TRUNCATE t");
    }
}

#[test]
fn prepared_stream_preserves_ordinary_transaction_framing() {
    let mut x = pair();
    rows(&mut x.p, "CREATE TABLE t (id int PRIMARY KEY, v text); CREATE PUBLICATION p FOR TABLE t");
    rows(&mut x.p, "SELECT 'init' FROM pg_create_logical_replication_slot('po', 'pgoutput')");
    rows(
        &mut x.p,
        "BEGIN; INSERT INTO t SELECT g, repeat('x', 100) FROM generate_series(1, 1000) g; PREPARE TRANSACTION 'pending'",
    );
    rows(&mut x.p, "INSERT INTO t VALUES (2000, 'between')");
    let tags = rows(
        &mut x.p,
        "SELECT chr(get_byte(data, 0)) FROM pg_logical_slot_get_binary_changes(\
         'po', NULL, NULL, 'proto_version', '4', 'publication_names', 'p', 'streaming', 'parallel')",
    );
    // PostgreSQL 18.6 streams the pending PREPARE, then frames the ordinary commit
    // independently: Begin, Relation, Insert (without a streamed xid), Commit.
    assert!(tags.iter().any(|t| t == "[Text(\"S\")]"), "{tags:?}");
    let tail = &tags[tags.len().saturating_sub(4)..];
    assert_eq!(tail, &["B", "R", "I", "C"].map(|t| format!("[Text({t:?})]")));
    rows(&mut x.p, "ROLLBACK PREPARED 'pending'");
    rows(&mut x.p, "SELECT pg_drop_replication_slot('po')");
}

#[test]
fn prepared_stream_without_two_phase_cleans_up() {
    let mut x = pair();
    x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
    for mode in ["on", "parallel"] {
        x.subscribe("s", "p", &format!("copy_data = false, streaming = {mode}"));
        rows(&mut x.p, "INSERT INTO t VALUES (0, 'first')");
        x.same("SELECT id, v FROM t ORDER BY id");
        rows(
            &mut x.p,
            "BEGIN; INSERT INTO t SELECT g, repeat('x', 100) FROM generate_series(1, 1000) g; PREPARE TRANSACTION 'pending'",
        );
        wait_for(
            &mut x.p,
            "SELECT sent_lsn >= pg_current_wal_lsn() FROM pg_stat_replication",
            &["[Bool(true)]".into()],
        );
        rows(&mut x.p, "INSERT INTO t VALUES (2000, 'between')");
        x.same("SELECT id, v FROM t ORDER BY id");
        rows(&mut x.p, "ROLLBACK PREPARED 'pending'");
        rows(&mut x.p, "INSERT INTO t SELECT g, repeat('y', 100) FROM generate_series(1, 1000) g");
        x.same("SELECT id, v FROM t ORDER BY id");
        rows(&mut x.s, "DROP SUBSCRIPTION s");
        x.both("TRUNCATE t");
    }
}

#[test]
fn finish_prepared_refuses_implicit_blocks() {
    let mut x = pair();
    for verb in ["COMMIT", "ROLLBACK"] {
        for sql in [
            format!("{verb} PREPARED 'missing'; SELECT 1"),
            format!("SELECT 1; {verb} PREPARED 'missing'"),
        ] {
            let error = x.p.query(&sql).unwrap_err();
            assert_eq!(error.code, "25001", "{sql}: {error:?}");
            assert_eq!(error.message, format!("{verb} PREPARED cannot run inside a transaction block"));
            assert_eq!(rows(&mut x.p, "SELECT 1"), vec!["[Int4(1)]"]);
        }
        let error = x.p.query(&format!("{verb} PREPARED 'missing'")).unwrap_err();
        assert_eq!(error.code, "42704", "{error:?}");
    }
}

/// A new logical slot waits for every transaction that has an id, the newest one too: what it
/// wrote before is in neither the slot's snapshot nor its stream otherwise.
#[test]
fn a_new_slot_waits_for_the_newest_writer() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &[], &[("wal_level", "logical")]);
    let mut o = e.connect(1, "postgres", "postgres", "t").unwrap();
    let make = "SELECT count(*) FROM pg_create_logical_replication_slot('s', 'test_decoding')";
    let kinds: [(&[&str], &str); 5] = [
        (&["BEGIN", "INSERT INTO t VALUES (10)"], "COMMIT"),
        (&["BEGIN", "SAVEPOINT a", "INSERT INTO t VALUES (10)", "RELEASE a", "SAVEPOINT b", "INSERT INTO t VALUES (11)"], "COMMIT"),
        (&["BEGIN", "INSERT INTO t VALUES (10)", "PREPARE TRANSACTION 'g'"], "COMMIT PREPARED 'g'"),
        (&["BEGIN", "TRUNCATE t"], "COMMIT"),
        (&["BEGIN", "DELETE FROM t"], "ROLLBACK"),
    ];
    for (work, end) in kinds {
        rows(&mut o, "DROP TABLE IF EXISTS t; CREATE TABLE t (i int); INSERT INTO t VALUES (1)");
        let mut w = e.connect(2, "postgres", "postgres", "t").unwrap();
        for sql in work {
            rows(&mut w, sql);
        }
        let mut c = e.connect(3, "postgres", "postgres", "t").unwrap();
        // It gives up as any wait for a lock does, and leaves nothing.
        for (limit, code) in [("lock_timeout", "55P03"), ("statement_timeout", "57014")] {
            rows(&mut c, &format!("SET {limit} = '50ms'"));
            assert_eq!(c.query(make).unwrap_err().code, code, "{work:?}");
            assert_eq!(rows(&mut o, "SELECT count(*) FROM pg_replication_slots"), ["[Int8(0)]"]);
            rows(&mut c, &format!("RESET {limit}"));
        }
        let by = e.clone();
        let made = std::thread::spawn(move || rows(&mut by.connect(4, "postgres", "postgres", "t").unwrap(), make));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!made.is_finished(), "a slot made beside {work:?}");
        rows(&mut w, end);
        assert_eq!(made.join().unwrap(), ["[Int8(1)]"]);
        rows(&mut o, "SELECT pg_drop_replication_slot('s')");
    }
}

/// A transaction's first write is in the change stream whichever way it goes in, rows copied
/// as stored among them.
#[test]
fn first_writes_are_logged() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &[], &[("wal_level", "logical")]);
    let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
    rows(&mut s, "CREATE TABLE f (i int, v text); CREATE TABLE t (i int, v text); INSERT INTO f SELECT g, 'v' || g FROM generate_series(1, 300) g");
    rows(&mut s, "SELECT pg_create_logical_replication_slot('s', 'test_decoding')");
    for (sql, n) in [
        ("INSERT INTO t SELECT * FROM f", 300),
        ("INSERT INTO t SELECT g, 'x' FROM generate_series(1, 40) g", 40),
        ("INSERT INTO t VALUES (1, 'a'), (2, 'b')", 2),
        ("UPDATE t SET v = 'c' WHERE i = 1", 3),
        ("DELETE FROM t WHERE i = 2", 3),
        ("BEGIN; SAVEPOINT a; INSERT INTO t SELECT * FROM f; ROLLBACK TO a; INSERT INTO t SELECT * FROM f WHERE i < 6; COMMIT", 5),
        ("DELETE FROM t", 300 + 40 + 2 - 3 + 5),
        ("CREATE TABLE u AS SELECT * FROM f", 300),
    ] {
        rows(&mut s, sql);
        let got = rows(&mut s, "SELECT count(*) FROM pg_logical_slot_get_changes('s', NULL, NULL) WHERE data LIKE 'table%'");
        assert_eq!(got, [format!("[Int8({n})]")], "{sql}");
    }
}

/// Tables first copied beside writers: the copy and the changes after it make the
/// publisher's table, whatever ran as a table's slot was made. Tables without a key too, one
/// filled by each transaction's first write, one with its whole rows as its identity.
#[test]
fn first_copies_beside_writers() {
    let mut x = pair();
    rows(&mut x.p, "CREATE PUBLICATION p FOR ALL TABLES");
    for t in 0..6 {
        x.both(&format!("CREATE TABLE c{t} (id int PRIMARY KEY, n int DEFAULT 0)"));
        rows(&mut x.p, &format!("INSERT INTO c{t} SELECT generate_series(1, 40)"));
    }
    x.both("CREATE TABLE src (i int, v text)");
    rows(&mut x.p, "INSERT INTO src SELECT g, 'v' || g FROM generate_series(1, 3) g");
    x.both("CREATE TABLE bare (i int, v text)");
    x.both("CREATE TABLE whole (i int, v text)");
    x.both("ALTER TABLE whole REPLICA IDENTITY FULL");
    rows(&mut x.p, "INSERT INTO whole SELECT g % 8, 'w' || g FROM generate_series(1, 40) g");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writers: Vec<_> = (0..4)
        .map(|k| {
            let (e, stop) = (x._pub_engine.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut s = e.connect(10 + k, "postgres", "postgres", "w").unwrap();
                let mut i = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    i += 1;
                    rows(&mut s, "INSERT INTO bare SELECT * FROM src");
                    rows(&mut s, &format!("UPDATE whole SET v = v || 'x' WHERE i = {k} AND length(v) < 60"));
                    rows(&mut s, "BEGIN");
                    for t in 0..6 {
                        rows(&mut s, &format!("UPDATE c{t} SET n = n + 1 WHERE id = {}", k * 10 + 1 + i % 10));
                    }
                    rows(&mut s, "COMMIT");
                }
            })
        })
        .collect();
    x.subscribe("s", "p", "copy_data = true");
    wait_for(&mut x.s, "SELECT count(*) FROM pg_subscription_rel WHERE srsubstate <> 'r'", &["[Int8(0)]".to_string()]);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writers.into_iter().for_each(|w| w.join().unwrap());
    for t in 0..6 {
        x.same(&format!("SELECT * FROM c{t} ORDER BY id"));
    }
    x.same("SELECT i, v, count(*) FROM bare GROUP BY 1, 2 ORDER BY 1");
    x.same("SELECT * FROM whole ORDER BY i, v");
}

/// A subscriber ends when it is told to while its subscription streams: its workers are no client
/// sessions a smart shutdown waits for, and one that waits for a lock (a prepared transaction's,
/// which nobody will give up) is interrupted. The next start applies what that one hadn't, once.
#[test]
fn a_streaming_subscriber_shuts_down() {
    let mut x = pair();
    x.both("CREATE TABLE t (id int PRIMARY KEY, n int)");
    rows(&mut x.p, "INSERT INTO t SELECT g, 0 FROM generate_series(1, 10) g");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
    x.subscribe("s", "p", "copy_data = true");
    x.same("SELECT * FROM t ORDER BY id");
    let kinds = "SELECT backend_type, count(*) FROM pg_stat_activity WHERE backend_type LIKE 'logical%apply%' GROUP BY 1";
    wait_for(&mut x.s, kinds, &["[Text(\"logical replication apply worker\"), Int8(1)]".to_string()]);
    assert_eq!(x._sub_engine.client_backends(), 0);
    rows(&mut x.s, "BEGIN; UPDATE t SET n = 100 WHERE id = 1; PREPARE TRANSACTION 'g'");
    rows(&mut x.p, "BEGIN; UPDATE t SET n = n + 1 WHERE id = 2; UPDATE t SET n = n + 1 WHERE id = 1; COMMIT");
    wait_for(&mut x.s, "SELECT count(*) FROM pg_locks WHERE locktype = 'transactionid' AND NOT granted", &["[Int8(1)]".to_string()]);
    let start = Instant::now();
    x._sub_engine.shutdown();
    assert!(start.elapsed() < Duration::from_secs(10), "ended after {:?}", start.elapsed());
    let Pair { _dirs: dirs, _pub_engine: publisher, _sub_engine: old, mut p, s, port: _ } = x;
    drop((s, old));
    let subscriber = open(dirs.1.path(), &["127.0.0.1"], &[]);
    let mut s = subscriber.connect(1, "postgres", "postgres", "t").unwrap();
    rows(&mut s, "ROLLBACK PREPARED 'g'");
    rows(&mut p, "UPDATE t SET n = n + 1 WHERE id > 8");
    let all = "SELECT * FROM t ORDER BY id";
    let want = rows(&mut p, all);
    wait_for(&mut s, all, &want);
    drop(s);
    subscriber.shutdown();
    publisher.shutdown();
}

/// A publisher that shuts down sends what it committed and waits until its subscriber has it.
#[test]
fn a_publisher_ends_once_its_subscriber_has_everything() {
    let mut x = pair();
    x.both("CREATE TABLE t (id int PRIMARY KEY, v text)");
    rows(&mut x.p, "CREATE PUBLICATION p FOR TABLE t");
    x.subscribe("s", "p", "copy_data = true");
    rows(&mut x.p, "INSERT INTO t VALUES (0, 'first')");
    x.same("SELECT * FROM t ORDER BY id");
    assert_eq!(x._pub_engine.client_backends(), 0);
    for i in 0..20 {
        rows(&mut x.p, &format!("INSERT INTO t SELECT g, 'v' || g FROM generate_series({}, {}) g", i * 1000 + 1, (i + 1) * 1000));
    }
    let start = Instant::now();
    x._pub_engine.shutdown();
    assert!(start.elapsed() < Duration::from_secs(30), "ended after {:?}", start.elapsed());
    assert_eq!(rows(&mut x.s, "SELECT count(*), max(id) FROM t"), ["[Int8(20001), Int4(20000)]"]);
}

/// The snapshot a slot's creation exports can be imported until the connection's next query, SQL
/// or a replication command, or its end; it sees its rows whatever is written since, and holds
/// VACUUM back no longer than that.
#[test]
fn a_slots_exported_snapshot_ends_with_the_next_query() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &[], &[("wal_level", "logical")]);
    let addr = pg_engine::server::spawn(e.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust }).unwrap().to_string();
    let mut o = e.connect(1, "postgres", "postgres", "t").unwrap();
    rows(&mut o, "CREATE TABLE t (i int, n int); INSERT INTO t SELECT g, 0 FROM generate_series(1, 200) g");
    rows(&mut o, "CREATE TABLE h (i int) WITH (autovacuum_enabled = off)");
    for (k, end) in [Some("IDENTIFY_SYSTEM"), Some("SELECT 1"), Some("nonsense"), None].into_iter().enumerate() {
        // (A walsender's connection: one more startup parameter behind the user's name.)
        let mut r = raw::Raw::connect(&addr, "postgres\0replication\0database");
        let made = r.query(&format!("CREATE_REPLICATION_SLOT s{k} LOGICAL test_decoding (SNAPSHOT 'export')"));
        let name = made.iter().find_map(|m| m.strip_prefix("D ")?.split('|').nth(2)).unwrap_or_else(|| panic!("{made:?}")).to_string();
        let import = format!("SET TRANSACTION SNAPSHOT '{name}'");
        let sum = "SELECT count(*), sum(n) FROM t";
        let want = rows(&mut o, sum);
        for sql in ["UPDATE t SET n = n + 1", "UPDATE t SET n = n + 1", "VACUUM t"] {
            rows(&mut o, sql);
        }
        let mut i = e.connect(5, "postgres", "postgres", "t").unwrap();
        rows(&mut i, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        rows(&mut i, &import);
        assert_eq!(rows(&mut i, sum), want, "{end:?}");
        rows(&mut i, "COMMIT");
        match end {
            Some(q) => drop(r.query(q)),
            None => drop(r),
        }
        // (A closed connection is noticed a little later.)
        let start = Instant::now();
        loop {
            rows(&mut i, "BEGIN ISOLATION LEVEL REPEATABLE READ");
            let got = i.query(&import).map(drop).map_err(|e| e.code);
            rows(&mut i, "ROLLBACK");
            if got == Err("42704") {
                break;
            }
            assert!(end.is_none() && start.elapsed() < Duration::from_secs(20), "{end:?}: {got:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        rows(&mut o, "INSERT INTO h SELECT generate_series(1, 300); DELETE FROM h");
        rows(&mut o, "VACUUM h");
        assert_eq!(rows(&mut o, "SELECT pg_relation_size('h')"), ["[Int8(0)]"], "VACUUM held back after {end:?}");
    }
}

/// A walsender whose client closed the connection while its new slot waited keeps no slot.
#[test]
fn a_slot_nobody_waits_for_any_more_goes() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &[], &[("wal_level", "logical")]);
    let addr = pg_engine::server::spawn(e.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust }).unwrap().to_string();
    let mut o = e.connect(1, "postgres", "postgres", "t").unwrap();
    rows(&mut o, "CREATE TABLE t (i int)");
    // (Closed at once; as a driver does it, Terminate first; and with another query behind.)
    for said in [None, Some((b'X', &b""[..])), Some((b'Q', &b"SELECT 1\0"[..]))] {
        let mut w = e.connect(2, "postgres", "postgres", "t").unwrap();
        rows(&mut w, "BEGIN; INSERT INTO t VALUES (1)");
        let mut r = raw::Raw::connect(&addr, "postgres\0replication\0database");
        r.send(b'Q', b"CREATE_REPLICATION_SLOT s LOGICAL test_decoding (SNAPSHOT 'export')\0");
        let waits = "SELECT count(*) FROM pg_locks WHERE locktype = 'transactionid' AND NOT granted";
        wait_for(&mut o, waits, &["[Int8(1)]".to_string()]);
        if let Some((t, body)) = said {
            r.send(t, body);
        }
        drop(r);
        rows(&mut w, "COMMIT");
        wait_for(&mut o, "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'walsender'", &["[Int8(0)]".to_string()]);
        assert_eq!(rows(&mut o, "SELECT count(*) FROM pg_replication_slots"), ["[Int8(0)]"], "{said:?}");
    }
}

/// What a client sends behind CREATE_REPLICATION_SLOT in one packet, as 18.6 takes it: its first
/// CopyDone is answered and ends the reading, so what follows is the next command; without one a
/// query there is refused. After a stream the connection reads nothing there at all.
#[test]
fn copy_done_behind_a_slots_creation() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &[], &[("wal_level", "logical")]);
    let addr = pg_engine::server::spawn(e.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust }).unwrap().to_string();
    let mut o = e.connect(1, "postgres", "postgres", "t").unwrap();
    rows(&mut o, "SELECT pg_create_logical_replication_slot('before', 'test_decoding')");
    let message = |t: u8, body: &[u8]| [&[t][..], &(body.len() as u32 + 4).to_be_bytes(), body].concat();
    let (q, c) = (message(b'Q', b"SELECT 1\0"), message(b'c', b""));
    let cases: [(bool, Vec<u8>, &str, i64); 5] = [
        (false, [c.clone(), q.clone()].concat(), "cTDCZTDCZ", 1),
        (false, [c.clone(), c.clone()].concat(), "cTDCZ", 1),
        (false, q.clone(), "E", 0),
        (true, q.clone(), "TDCZTDCZ", 1),
        (true, c.clone(), "TDCZ", 1),
    ];
    for (streamed, behind, want, left) in cases {
        let mut r = raw::Raw::connect(&addr, "postgres\0replication\0database");
        if streamed {
            r.send(b'Q', b"START_REPLICATION SLOT before LOGICAL 0/0\0");
            assert_eq!(r.next_within(Duration::from_secs(20)).map(|m| m.0), Some(b'W'));
            r.send(b'c', b"");
            r.read();
        }
        let make = message(b'Q', b"CREATE_REPLICATION_SLOT s LOGICAL test_decoding (SNAPSHOT 'nothing')\0");
        r.send_raw(&[make, behind].concat());
        let mut got = String::new();
        while let Some((t, _)) = r.next_within(Duration::from_millis(1500)) {
            got.push(t as char);
        }
        assert_eq!(got, want, "streamed before: {streamed}");
        assert_eq!(rows(&mut o, "SELECT count(*) FROM pg_replication_slots WHERE slot_name = 's'"), [format!("[Int8({left})]")]);
        drop(r);
        rows(&mut o, "SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE slot_name = 's'");
    }
}
