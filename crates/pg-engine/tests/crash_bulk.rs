//! kill -9 during big COPYs and UPDATEs: a child process (this test binary run again) loads
//! data in big transactions, each spilling its writes to disk (`txn::spill`) and committed as
//! an ingested SST, and is killed at a random moment; the database reopened must hold every
//! transaction whose COMMIT returned, none of the one cut short (all or nothing), indexes
//! agreeing with the rows, and no spilled files left.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

const ROWS: i64 = 20_000;

fn open(dir: &Path) -> std::sync::Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 8 << 20,
        memtable_bytes: 1 << 20,
        sync: true,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        outbound: Vec::new(),
        locale: Default::default(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: Vec::new(),
    })
    .unwrap()
}

fn one(s: &mut Session, sql: &str) -> String {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    format!("{:?}", r.last().unwrap().rows)
}

/// The child: batch k COPYs ids [k * ROWS, (k + 1) * ROWS) with n = 0 and then sets n = k
/// on every one of them by UPDATE, in one transaction; after its COMMIT returns, `k` goes
/// into the log (fsynced).
#[test]
fn crash_child() {
    let Ok(dir) = std::env::var("CRASH_BULK_DIR") else {
        return;
    };
    let dir = Path::new(&dir);
    let eng = pg_engine::storage::with_txn_spill_bytes(256 << 10, || open(&dir.join("data")));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE IF NOT EXISTS t (id int PRIMARY KEY, v text, n int)").unwrap();
    s.query("CREATE INDEX IF NOT EXISTS t_n ON t (n)").unwrap();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("committed"))
        .unwrap();
    // (After a kill, on from the last batch in the table.)
    let r = s.query("SELECT coalesce(max(id), 0) FROM t").unwrap();
    let first = match &r.last().unwrap().rows[0][0] {
        pg_engine::types::Value::Int4(m) => *m as i64 / ROWS + 1,
        v => panic!("{v:?}"),
    };
    // (Killed long before the last.)
    for k in first..first + 1000 {
        let mut data = String::new();
        for id in k * ROWS..(k + 1) * ROWS {
            data.push_str(&format!("{id}\tvalue {id} of batch {k}\t0\n"));
        }
        s.query("BEGIN").unwrap();
        s.query_copy("COPY t FROM STDIN", data.as_bytes()).unwrap();
        s.query(&format!("UPDATE t SET n = {k} WHERE id >= {} AND id < {}", k * ROWS, (k + 1) * ROWS))
            .unwrap();
        s.query("COMMIT").unwrap();
        log.write_all(format!("{k}\n").as_bytes()).unwrap(); // (One write: a kill between the number and its newline would join it to the next round's first.)
        log.sync_all().unwrap();
    }
}

#[test]
fn kill_during_big_copy_and_update() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    for (round, ms) in [700u64, 1900, 3100].into_iter().enumerate() {
        let mut child = std::process::Command::new(&exe)
            .args(["--exact", "crash_child", "--nocapture", "--test-threads=1"])
            .env("CRASH_BULK_DIR", tmp.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Wait for some batches to commit, then cut one short.
        let start = std::time::Instant::now();
        let committed = |p: &Path| std::fs::read_to_string(p.join("committed")).unwrap_or_default();
        while committed(tmp.path()).lines().count() < round + 1
            && start.elapsed() < Duration::from_secs(300)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(ms));
        child.kill().unwrap();
        child.wait().unwrap();

        let done: Vec<i64> = committed(tmp.path()).lines().map(|l| l.parse().unwrap()).collect();
        assert!(!done.is_empty(), "round {round}: nothing committed");
        let eng = open(&tmp.path().join("data"));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let max = *done.iter().max().unwrap();
        for k in 1..=max + 1 {
            let (lo, hi) = (k * ROWS, (k + 1) * ROWS);
            let got = one(&mut s, &format!("SELECT count(*), count(*) FILTER (WHERE n = {k}) FROM t WHERE id >= {lo} AND id < {hi}"));
            if done.contains(&k) {
                assert_eq!(got, format!("[[Int8({ROWS}), Int8({ROWS})]]"), "round {round} batch {k}");
            } else {
                // The batch cut short: all of it (its COMMIT returned, the log write didn't
                // happen) or none.
                assert!(
                    got == "[[Int8(0), Int8(0)]]" || got == format!("[[Int8({ROWS}), Int8({ROWS})]]"),
                    "round {round} batch {k}: {got}"
                );
            }
        }
        // The indexes agree with the rows.
        let rows = one(&mut s, "SELECT count(*), sum(n) FROM t");
        s.query("SET enable_seqscan = off").unwrap();
        s.query("SET enable_bitmapscan = off").unwrap();
        let by_n = one(&mut s, "SELECT count(*), sum(n) FROM t WHERE n >= 0");
        let by_id = one(&mut s, "SELECT count(*), sum(n) FROM t WHERE id >= 0");
        assert_eq!(rows, by_n, "round {round}");
        assert_eq!(rows, by_id, "round {round}");
        drop(s);
        eng.shutdown();
        // Nothing is left of the spilled writes.
        for d in std::fs::read_dir(tmp.path().join("data").join("base")).unwrap() {
            let spill = d.unwrap().path().join("spill");
            let left = std::fs::read_dir(&spill).map(|d| d.count()).unwrap_or(0);
            assert_eq!(left, 0, "round {round}: {}", spill.display());
        }
    }
}

/// (Half of a batch deleted, its row and two index entries each: past the deletions that
/// make a compaction due, `storage::deletions_due`.)
const DEL_ROWS: i64 = 44_000;

/// The child of `kill_during_compactions_after_deletes`: batch k, one transaction, COPYs
/// `DEL_ROWS` rows with k into table d, deletes the even ids of batch k - 1 and adds k to the
/// small table c, then (its own transaction) updates c's row k: the store compacts the
/// deletions' runs at the L0 trigger (waiting for the commit's snapshot to go), and the small
/// files each commit leaves (c's writes, the catalog's) at once, merged only with the L1 files
/// they have keys in. After the batch's COMMIT returns, `k` goes into the log (fsynced).
#[test]
fn deletes_child() {
    let Ok(dir) = std::env::var("CRASH_DELETES_DIR") else {
        return;
    };
    let dir = Path::new(&dir);
    let eng = pg_engine::storage::with_txn_spill_bytes(256 << 10, || open(&dir.join("data")));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    for sql in [
        "CREATE TABLE IF NOT EXISTS d (id int PRIMARY KEY, v text, k int)",
        "CREATE INDEX IF NOT EXISTS d_k ON d (k)",
        "CREATE TABLE IF NOT EXISTS c (k int PRIMARY KEY, n int)",
    ] {
        s.query(sql).unwrap();
    }
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("committed")).unwrap();
    let first = match &s.query("SELECT coalesce(max(k), 0) FROM c").unwrap().last().unwrap().rows[0][0] {
        pg_engine::types::Value::Int4(m) => *m as i64 + 1,
        v => panic!("{v:?}"),
    };
    for k in first..first + 1000 {
        let mut rows = String::new();
        for id in k * DEL_ROWS..(k + 1) * DEL_ROWS {
            rows.push_str(&format!("{id}\tvalue {id} of batch {k}\t{k}\n"));
        }
        s.query("BEGIN").unwrap();
        s.query_copy("COPY d FROM STDIN", rows.as_bytes()).unwrap();
        s.query(&format!("DELETE FROM d WHERE k = {} AND id % 2 = 0", k - 1)).unwrap();
        s.query(&format!("INSERT INTO c VALUES ({k}, 0)")).unwrap();
        s.query("COMMIT").unwrap();
        s.query(&format!("UPDATE c SET n = {k} WHERE k = {k}")).unwrap();
        log.write_all(format!("{k}\n").as_bytes()).unwrap(); // (One write: a kill between the number and its newline would join it to the next round's first.)
        log.sync_all().unwrap();
    }
}

/// kill -9 while bulk DELETEs' runs and the small files beside them are compacted: every
/// batch whose COMMIT returned is there with its predecessor's even ids gone, the one cut
/// short all or nothing, and the indexes agree with the rows.
#[test]
fn kill_during_compactions_after_deletes() {
    // (The engine's statements on a thread with the stack a server's sessions have: a debug
    // build's frames overflow a test thread's.)
    std::thread::Builder::new().stack_size(64 << 20).spawn(compactions_after_deletes).unwrap().join().unwrap();
}

fn compactions_after_deletes() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    for (round, ms) in [800u64, 2100, 3500].into_iter().enumerate() {
        let mut child = std::process::Command::new(&exe)
            .args(["--exact", "deletes_child", "--nocapture", "--test-threads=1"])
            .env("CRASH_DELETES_DIR", tmp.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let committed = |p: &Path| std::fs::read_to_string(p.join("committed")).unwrap_or_default();
        while committed(tmp.path()).lines().count() < 2 * (round + 1) && start.elapsed() < Duration::from_secs(300) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(ms));
        child.kill().unwrap();
        child.wait().unwrap();

        let done: Vec<i64> = committed(tmp.path()).lines().map(|l| l.parse().unwrap()).collect();
        assert!(!done.is_empty(), "round {round}: nothing committed");
        let max = *done.iter().max().unwrap();
        let eng = open(&tmp.path().join("data"));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let last = match one(&mut s, "SELECT max(k) FROM c") {
            x if x == format!("[[Int4({max})]]") => max,
            x if x == format!("[[Int4({})]]", max + 1) => max + 1,
            x => panic!("round {round}: c's last {x}, logged {max}"),
        };
        // (Every batch but the last lost its even ids, half of them.)
        let n = last * DEL_ROWS - (last - 1) * DEL_ROWS / 2;
        let sum: i64 = (1..=last).map(|k| if k == last { k * DEL_ROWS } else { k * DEL_ROWS / 2 }).sum();
        let want = format!("[[Int8({n}), Int8({sum})]]");
        assert_eq!(one(&mut s, "SELECT count(*), sum(k) FROM d"), want, "round {round}");
        assert_eq!(one(&mut s, &format!("SELECT count(*) FROM d WHERE id % 2 = 0 AND k < {last}")), "[[Int8(0)]]", "round {round}");
        // (c has a row per batch committed, every logged one's updated; only one cut short may
        // not be. Read the rows not updated, a few: an IN list of every logged batch overflowed
        // a debug build's stack.)
        assert_eq!(one(&mut s, "SELECT count(*) FROM c"), format!("[[Int8({last})]]"), "round {round}");
        let r = s.query("SELECT k FROM c WHERE n <> k").unwrap();
        for row in &r.last().unwrap().rows {
            let pg_engine::types::Value::Int4(k) = row[0] else { panic!("round {round}: {row:?}") };
            assert!(!done.contains(&(k as i64)), "round {round}: batch {k} logged, its update not there");
        }
        s.query("SET enable_seqscan = off").unwrap();
        s.query("SET enable_bitmapscan = off").unwrap();
        assert_eq!(one(&mut s, "SELECT count(*), sum(k) FROM d WHERE k >= 0"), want, "round {round}");
        assert_eq!(one(&mut s, "SELECT count(*), sum(k) FROM d WHERE id >= 0"), want, "round {round}");
        drop(s);
        eng.shutdown();
    }
}

/// (A batch: with its primary key's and its index's entries, deleting one makes past the
/// deletions a compaction is due for, `storage::deletions_due`.)
const REW_ROWS: i64 = 30_000;

/// The child of `kill_around_a_bulk_delete_and_its_rewrite`: round k loads batch k into
/// table r, updates every even id of the table (new versions over the table's files, in the
/// commit's own file), then deletes every older batch by a sequential scan, each statement a
/// transaction: the DELETE's scan writes the rows it leaves as the table's file
/// (`storage::rewrite`), which takes the old files' place some time after its COMMIT
/// returned. After that COMMIT, `k` goes into the log (fsynced), and the rewrites put in
/// place so far into `installed`.
#[test]
fn rewrite_child() {
    let Ok(dir) = std::env::var("CRASH_REWRITE_DIR") else {
        return;
    };
    // (As `big_tables::bulk_delete_rewrites_the_table`: the table too big to model, so its
    // DELETE's scan reads the rows as stored, the one a rewrite takes; a few thousand
    // deletions as the many that make a compaction due.)
    pg_engine::exec::sizing::with_max_versions(500, || pg_engine::storage::rewrite::with_limits(2048, 2048, || rewrite_work(Path::new(&dir))));
}

fn rewrite_work(dir: &Path) {
    // (A megabyte of a transaction's writes goes to files of its own: a load's rows are the
    // table's files as they are, and an UPDATE's a file past the small ones a compaction
    // merges at once.)
    let eng = pg_engine::storage::with_txn_spill_bytes(1 << 20, || open(&dir.join("data")));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    for sql in [
        "CREATE TABLE IF NOT EXISTS r (id int NOT NULL, v text, k int, n int) WITH (autovacuum_enabled = off)",
        "CREATE UNIQUE INDEX IF NOT EXISTS r_id ON r (id)",
        // (A batch's rows share their k: each load adds a key of 30,000 entries past the
        // index's end, `sizing::btest`'s splits of a leaf of one key.)
        "CREATE INDEX IF NOT EXISTS r_k ON r (k)",
        "SET enable_indexscan = off",
        "SET enable_bitmapscan = off",
    ] {
        s.query(sql).unwrap();
    }
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("committed")).unwrap();
    let first = match &s.query("SELECT coalesce(max(k), 0) FROM r").unwrap().last().unwrap().rows[0][0] {
        pg_engine::types::Value::Int4(m) => *m as i64 + 1,
        v => panic!("{v:?}"),
    };
    for k in first..first + 1000 {
        s.query(&format!(
            "INSERT INTO r SELECT g, md5(g::text) || md5((g + 1)::text) || md5((g + 2)::text), {k}, 0 FROM generate_series({}, {}) g",
            k * REW_ROWS,
            (k + 1) * REW_ROWS - 1
        ))
        .unwrap();
        s.query("UPDATE r SET n = n + 1 WHERE id % 2 = 0").unwrap();
        // (The store's background work on the two commits done: a rewrite starts only then.)
        let waited = std::time::Instant::now();
        while eng.background_running_for_test() && waited.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(2));
        }
        s.query(&format!("DELETE FROM r WHERE k < {k}")).unwrap();
        log.write_all(format!("{k}\n").as_bytes()).unwrap(); // (One write: a kill between the number and its newline would join it to the next round's first.)
        log.sync_all().unwrap();
        let installed = pg_engine::storage::rewrite::INSTALLED.load(std::sync::atomic::Ordering::Relaxed);
        std::fs::write(dir.join("installed"), installed.to_string()).unwrap();
    }
}

/// kill -9 around bulk DELETEs whose scans rewrite the table: between a DELETE's commit and
/// its file going in the old files and the deletions are there, during it one or the other.
/// So every statement whose COMMIT returned is there whole and the one cut short all or
/// nothing: each batch has all its rows or none, none older than the last logged DELETE's,
/// every even id of a batch updated as often as the others, and the indexes agree with the
/// rows.
#[test]
fn kill_around_a_bulk_delete_and_its_rewrite() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(|| pg_engine::exec::sizing::with_max_versions(500, around_a_rewrite)).unwrap().join().unwrap();
}

fn around_a_rewrite() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut installed = 0u64;
    for (round, ms) in [300u64, 900, 1700].into_iter().enumerate() {
        let mut child = std::process::Command::new(&exe)
            .args(["--exact", "rewrite_child", "--nocapture", "--test-threads=1"])
            .env("CRASH_REWRITE_DIR", tmp.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let committed = |p: &Path| std::fs::read_to_string(p.join("committed")).unwrap_or_default();
        while committed(tmp.path()).lines().count() < 3 * (round + 1) && start.elapsed() < Duration::from_secs(300) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(ms));
        child.kill().unwrap();
        child.wait().unwrap();
        installed += std::fs::read_to_string(tmp.path().join("installed")).ok().and_then(|n| n.trim().parse::<u64>().ok()).unwrap_or(0);

        let done: Vec<i64> = committed(tmp.path()).lines().map(|l| l.parse().unwrap()).collect();
        assert!(!done.is_empty(), "round {round}: nothing committed");
        let max = *done.iter().max().unwrap();
        let eng = open(&tmp.path().join("data"));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        // Each batch there: whole, its even ids updated alike, its odd ones never.
        let batches = s
            .query("SELECT k, count(*), min(n) FILTER (WHERE id % 2 = 0), max(n) FILTER (WHERE id % 2 = 0), max(n) FILTER (WHERE id % 2 = 1), min(id), max(id) FROM r GROUP BY k ORDER BY k")
            .unwrap();
        let rows = &batches.last().unwrap().rows;
        let int = |v: &pg_engine::types::Value| match v {
            pg_engine::types::Value::Int4(x) => *x as i64,
            pg_engine::types::Value::Int8(x) => *x,
            v => panic!("round {round}: {v:?}"),
        };
        assert!(matches!(rows.len(), 1 | 2), "round {round}: {} batches after {max}", rows.len());
        let mut evens = Vec::new();
        for r in rows {
            let (k, n, lo, hi, odd, first, last) = (int(&r[0]), int(&r[1]), int(&r[2]), int(&r[3]), int(&r[4]), int(&r[5]), int(&r[6]));
            assert_eq!((n, first, last), (REW_ROWS, k * REW_ROWS, (k + 1) * REW_ROWS - 1), "round {round}: batch {k}");
            assert_eq!((lo, odd), (hi, 0), "round {round}: batch {k}'s updates");
            assert!(k >= max, "round {round}: batch {k} after batch {max}'s DELETE");
            evens.push((k, hi));
        }
        // (A batch is updated in its own round and in the next: an older one once more.)
        match evens[..] {
            [(k, n)] => assert_eq!(n, 1, "round {round}: batch {k} alone"),
            [(a, x), (b, y)] => assert!(b == a + 1 && (x, y) == (y + 1, y) && y <= 1, "round {round}: batches {a} and {b} updated {x} and {y} times"),
            _ => unreachable!(),
        }
        let total = one(&mut s, "SELECT count(*), sum(n), sum(k) FROM r");
        s.query("SET enable_seqscan = off").unwrap();
        s.query("SET enable_bitmapscan = off").unwrap();
        assert_eq!(one(&mut s, "SELECT count(*), sum(n), sum(k) FROM r WHERE k >= 0"), total, "round {round}");
        assert_eq!(one(&mut s, "SELECT count(*), sum(n), sum(k) FROM r WHERE id >= 0"), total, "round {round}");
        drop(s);
        eng.shutdown();
    }
    assert!(installed > 0, "no DELETE's rewrite went in");
}

const PART_ROWS: i64 = 5_000;

/// The child of `kill_during_compactions_of_many_tables`: batch k adds `PART_ROWS` rows to
/// table a and, in the same transaction, empties table b (TRUNCATE) and refills it with the
/// batch's rows, then adds a row to c; the store compacts all along, its outputs ending where
/// a table's or an index's keys do (`storage::part_ends`), and drops b's old files whole.
/// After its COMMIT returns, `k` goes into the log (fsynced).
#[test]
fn parts_child() {
    let Ok(dir) = std::env::var("CRASH_PARTS_DIR") else {
        return;
    };
    let dir = Path::new(&dir);
    let eng = pg_engine::storage::with_txn_spill_bytes(256 << 10, || open(&dir.join("data")));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    for sql in [
        "CREATE TABLE IF NOT EXISTS a (id int PRIMARY KEY, v text, k int)",
        "CREATE INDEX IF NOT EXISTS a_k ON a (k)",
        "CREATE TABLE IF NOT EXISTS b (id int PRIMARY KEY, k int)",
        "CREATE TABLE IF NOT EXISTS c (k int PRIMARY KEY)",
    ] {
        s.query(sql).unwrap();
    }
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("committed")).unwrap();
    let first = match &s.query("SELECT coalesce(max(k), 0) FROM a").unwrap().last().unwrap().rows[0][0] {
        pg_engine::types::Value::Int4(m) => *m as i64 + 1,
        v => panic!("{v:?}"),
    };
    for k in first..first + 1000 {
        let mut rows = String::new();
        for id in k * PART_ROWS..(k + 1) * PART_ROWS {
            rows.push_str(&format!("{id}\tvalue {id} of batch {k}\t{k}\n"));
        }
        s.query("BEGIN").unwrap();
        s.query_copy("COPY a FROM STDIN", rows.as_bytes()).unwrap();
        s.query("TRUNCATE b").unwrap();
        s.query(&format!("INSERT INTO b SELECT id, k FROM a WHERE k = {k}")).unwrap();
        s.query(&format!("INSERT INTO c VALUES ({k})")).unwrap();
        s.query("COMMIT").unwrap();
        log.write_all(format!("{k}\n").as_bytes()).unwrap(); // (One write: a kill between the number and its newline would join it to the next round's first.)
        log.sync_all().unwrap();
    }
}

#[test]
fn kill_during_compactions_of_many_tables() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    for (round, ms) in [900u64, 2300, 3700].into_iter().enumerate() {
        let mut child = std::process::Command::new(&exe)
            .args(["--exact", "parts_child", "--nocapture", "--test-threads=1"])
            .env("CRASH_PARTS_DIR", tmp.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let committed = |p: &Path| std::fs::read_to_string(p.join("committed")).unwrap_or_default();
        while committed(tmp.path()).lines().count() < 2 * (round + 1) && start.elapsed() < Duration::from_secs(300) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(ms));
        child.kill().unwrap();
        child.wait().unwrap();

        let done: Vec<i64> = committed(tmp.path()).lines().map(|l| l.parse().unwrap()).collect();
        assert!(!done.is_empty(), "round {round}: nothing committed");
        let max = *done.iter().max().unwrap();
        let eng = open(&tmp.path().join("data"));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        // The batch cut short is all there (its COMMIT returned before the log write) or not.
        let last = match one(&mut s, "SELECT max(k) FROM c") {
            x if x == format!("[[Int4({max})]]") => max,
            x if x == format!("[[Int4({})]]", max + 1) => max + 1,
            x => panic!("round {round}: c's last {x}, logged {max}"),
        };
        let n = last * PART_ROWS;
        let sum: i64 = (1..=last).map(|k| k * PART_ROWS).sum();
        let want = format!("[[Int8({n}), Int8({sum})]]");
        let b = format!("[[Int8({PART_ROWS}), Int4({last}), Int4({last})]]");
        assert_eq!(one(&mut s, "SELECT count(*), sum(k) FROM a"), want, "round {round}");
        assert_eq!(one(&mut s, "SELECT count(*), min(k), max(k) FROM b"), b, "round {round}");
        assert_eq!(one(&mut s, "SELECT count(*) FROM c"), format!("[[Int8({last})]]"), "round {round}");
        // The indexes agree with the rows.
        s.query("SET enable_seqscan = off").unwrap();
        s.query("SET enable_bitmapscan = off").unwrap();
        assert_eq!(one(&mut s, "SELECT count(*), sum(k) FROM a WHERE k >= 0"), want, "round {round}");
        assert_eq!(one(&mut s, "SELECT count(*), sum(k) FROM a WHERE id >= 0"), want, "round {round}");
        assert_eq!(one(&mut s, "SELECT count(*), min(k), max(k) FROM b WHERE id >= 0"), b, "round {round}");
        drop(s);
        eng.shutdown();
    }
}

/// The child of `kill_at_each_phase_of_a_concurrent_index_build`: a table, and a concurrent
/// index build held where `CRASH_CIC_PHASE` says: `build`, by a writer's open transaction
/// (after the index's first transaction, waiting for writers before the build); `valid`, by a
/// REPEATABLE READ snapshot (after the build's commit, waiting for older snapshots before the
/// index is made valid). "waiting" in the directory once the catalog shows the phase it waits
/// in committed (the index there, not ready; ready), and a moment after; then it is killed.
#[test]
fn cic_child() {
    let (Ok(dir), Ok(phase)) = (std::env::var("CRASH_CIC_DIR"), std::env::var("CRASH_CIC_PHASE")) else {
        return;
    };
    let dir = Path::new(&dir);
    let eng = open(&dir.join("data"));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE c (id int, v int)").unwrap();
    s.query("INSERT INTO c SELECT g, g FROM generate_series(1, 2000) g").unwrap();
    let mut h = eng.connect(2, "postgres", "postgres", "t").unwrap();
    let want = match phase.as_str() {
        "build" => {
            h.query("BEGIN").unwrap();
            h.query("INSERT INTO c VALUES (0, 0)").unwrap();
            "[[Bool(false)]]"
        }
        _ => {
            h.query("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
            h.query("SELECT count(*) FROM c").unwrap();
            "[[Bool(true)]]"
        }
    };
    let e2 = eng.clone();
    let out = dir.to_path_buf();
    std::thread::spawn(move || {
        let mut a = e2.connect(3, "postgres", "postgres", "t").unwrap();
        let r = a.query("CREATE INDEX CONCURRENTLY c_v ON c (v)");
        std::fs::write(out.join("cic_result"), format!("{:?}", r.map(|_| ()))).unwrap();
    });
    // (What the view showed, for the parent's message if it never shows `want`.)
    let mut seen = std::collections::BTreeSet::new();
    loop {
        let p = one(&mut s, "SELECT i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname = 'c_v'");
        if p == want {
            // (Committed: the next transaction is at its wait a moment later.)
            std::thread::sleep(Duration::from_millis(300));
            break;
        }
        if seen.insert(p.clone()) {
            std::fs::write(dir.join("phases_seen"), format!("{seen:?}")).unwrap();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::write(dir.join("waiting"), b"").unwrap();
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// The REINDEX CONCURRENTLY child of `kill_at_each_phase_of_a_concurrent_reindex`: the
/// statement held at phase CRASH_RIC_PHASE, then this waits to be killed.
#[test]
fn ric_child() {
    let (Ok(dir), Ok(phase)) = (std::env::var("CRASH_RIC_DIR"), std::env::var("CRASH_RIC_PHASE")) else {
        return;
    };
    let dir = Path::new(&dir);
    let eng = open(&dir.join("data"));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE c (id int, v int)").unwrap();
    s.query("INSERT INTO c SELECT g, g FROM generate_series(1, 2000) g").unwrap();
    s.query("CREATE INDEX c_v ON c (v)").unwrap();
    let mut h = eng.connect(2, "postgres", "postgres", "t").unwrap();
    // (The index the phase shows, and its indisready there.)
    let (name, want) = match phase.as_str() {
        "build" => {
            h.query("BEGIN").unwrap();
            h.query("INSERT INTO c VALUES (0, 0)").unwrap();
            ("c_v_ccnew", "[[Bool(false)]]")
        }
        "valid" => {
            h.query("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
            h.query("SELECT count(*) FROM c").unwrap();
            ("c_v_ccnew", "[[Bool(true)]]")
        }
        _ => {
            h.query("BEGIN").unwrap();
            h.query("SELECT count(*) FROM c WHERE id = 5").unwrap();
            // (Idle, as the wire server leaves it before ReadyForQuery: its statement's
            // snapshot gone, its lock kept.)
            h.note_idle();
            ("c_v_ccold", "[[Bool(true)]]")
        }
    };
    let e2 = eng.clone();
    let out = dir.to_path_buf();
    std::thread::spawn(move || {
        let mut a = e2.connect(3, "postgres", "postgres", "t").unwrap();
        let r = a.query("REINDEX INDEX CONCURRENTLY c_v");
        std::fs::write(out.join("ric_result"), format!("{:?}", r.map(|_| ()))).unwrap();
    });
    let mut seen = std::collections::BTreeSet::new();
    loop {
        let p = one(&mut s, &format!("SELECT i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname = '{name}'"));
        if p == want {
            // (Committed: the next transaction is at its wait a moment later.)
            std::thread::sleep(Duration::from_millis(300));
            break;
        }
        if seen.insert(p.clone()) {
            std::fs::write(dir.join("phases_seen"), format!("{seen:?}")).unwrap();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::write(dir.join("waiting"), b"").unwrap();
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// kill -9 of a REINDEX CONCURRENTLY in its transactions: before the swap, the index is as it
/// was and its copy `c_v_ccnew` INVALID (not ready while the statement waited for the writers
/// before the build, ready while it waited for the older snapshots); after the swap, the new
/// index is `c_v`, valid, and the old one `c_v_ccold`, INVALID (and ready, waited out before it
/// was marked dead), as PostgreSQL 18 leaves them. The leftover's DROP INDEX removes it, and
/// `c_v` answers with the rows.
#[test]
fn kill_at_each_phase_of_a_concurrent_reindex() {
    let exe = std::env::current_exe().unwrap();
    for (phase, left, ready) in [("build", "c_v_ccnew", false), ("valid", "c_v_ccnew", true), ("drop", "c_v_ccold", true)] {
        let tmp = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(&exe)
            .args(["--exact", "ric_child", "--nocapture", "--test-threads=1"])
            .env("CRASH_RIC_DIR", tmp.path())
            .env("CRASH_RIC_PHASE", phase)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        while !tmp.path().join("waiting").exists() {
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "{phase}: the reindex never waited there; it returned {:?}; the view showed {:?}",
                std::fs::read_to_string(tmp.path().join("ric_result")).ok(),
                std::fs::read_to_string(tmp.path().join("phases_seen")).ok()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let eng = open(&tmp.path().join("data"));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let state = |s: &mut Session, n: &str| one(s, &format!("SELECT i.indisvalid, i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname = '{n}'"));
        assert_eq!(state(&mut s, "c_v"), "[[Bool(true), Bool(true)]]", "{phase}");
        assert_eq!(state(&mut s, left), format!("[[Bool(false), Bool({ready})]]"), "{phase}");
        s.query(&format!("DROP INDEX {left}")).unwrap();
        assert_eq!(one(&mut s, "SELECT count(*) FROM pg_index WHERE indrelid = 'c'::regclass"), "[[Int8(1)]]", "{phase}");
        s.query("SET enable_seqscan = off").unwrap();
        s.query("SET enable_bitmapscan = off").unwrap();
        // (The writer's uncommitted row is gone with it.)
        assert_eq!(one(&mut s, "SELECT count(*), sum(id) FROM c WHERE v >= 0"), "[[Int8(2000), Int8(2001000)]]", "{phase}");
        drop(s);
        eng.shutdown();
    }
}

/// kill -9 of a concurrent index build in each of its transactions (commits are fsynced, so a
/// power cut keeps what a kill keeps): the index the build's committed transactions left is
/// INVALID, as PostgreSQL 18 leaves it there, not ready while it waited for the writers before
/// its build and ready while it waited for the older snapshots before it was made valid; a
/// DROP INDEX removes it, and a REINDEX builds it valid, its entries those of the rows.
#[test]
fn kill_at_each_phase_of_a_concurrent_index_build() {
    let exe = std::env::current_exe().unwrap();
    for (phase, ready) in [("build", false), ("valid", true)] {
        let tmp = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(&exe)
            .args(["--exact", "cic_child", "--nocapture", "--test-threads=1"])
            .env("CRASH_CIC_DIR", tmp.path())
            .env("CRASH_CIC_PHASE", phase)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        while !tmp.path().join("waiting").exists() {
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "{phase}: the build never waited there; it returned {:?}; the view showed {:?}",
                std::fs::read_to_string(tmp.path().join("cic_result")).ok(),
                std::fs::read_to_string(tmp.path().join("phases_seen")).ok()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let eng = open(&tmp.path().join("data"));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let state = |s: &mut Session| one(s, "SELECT i.indisvalid, i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname = 'c_v'");
        assert_eq!(state(&mut s), format!("[[Bool(false), Bool({ready})]]"), "{phase}");
        // (The writer's uncommitted row is gone with it.)
        assert_eq!(one(&mut s, "SELECT count(*) FROM c"), "[[Int8(2000)]]", "{phase}");
        s.query("REINDEX INDEX c_v").unwrap();
        assert_eq!(state(&mut s), "[[Bool(true), Bool(true)]]", "{phase}");
        s.query("SET enable_seqscan = off").unwrap();
        s.query("SET enable_bitmapscan = off").unwrap();
        assert_eq!(one(&mut s, "SELECT count(*), sum(id) FROM c WHERE v >= 0"), "[[Int8(2000), Int8(2001000)]]", "{phase}");
        s.query("DROP INDEX c_v").unwrap();
        assert_eq!(one(&mut s, "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname = 'c_v'"), "[[Int8(0)]]", "{phase}");
        drop(s);
        eng.shutdown();
    }
}
