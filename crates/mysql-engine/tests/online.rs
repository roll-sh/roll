//! ALTER TABLE beside writers, and what its clauses may ask for.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use support::{Client, Server};

/// More rows than are changed at once.
async fn table(c: &mut Client, sql: &str) {
    c.run(sql).await;
    c.run("INSERT INTO t (id, a, b) VALUES (1, 1, 'r1')").await;
    for n in 0..14 {
        let by = 1 << n;
        assert_eq!(c.run(&format!("INSERT INTO t (id, a, b) SELECT id + {by}, a + {by}, CONCAT('r', id + {by}) FROM t")).await, format!("ok {by}"));
    }
}

/// Writers that insert, move, change and delete rows until they are told to stop: how many statements
/// each did, and the longest that one took.
struct Writers {
    stop: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    all: Vec<tokio::task::JoinHandle<Duration>>,
}

async fn writers(s: &Server) -> Writers {
    let (stop, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
    let mut all = Vec::new();
    for w in 0..4u64 {
        let (mut c, stop, done) = (s.connect(Some("test")).await, stop.clone(), done.clone());
        all.push(tokio::spawn(async move {
            let (mut n, mut slowest) = (w * 7919 + 1, Duration::ZERO);
            for turn in 0.. {
                if stop.load(Relaxed) {
                    break;
                }
                n = n * 48_271 % 2_147_483_647;
                let (id, new) = (n % 16_384 + 1, 1_000_000 * (w + 1) + turn);
                let sql = match turn % 6 {
                    0 => format!("INSERT INTO t (id, a, b) VALUES ({new}, {new}, 'new')"),
                    1 => format!("UPDATE t SET a = {new}, b = 'changed' WHERE id = {id}"),
                    2 => format!("DELETE FROM t WHERE id = {id}"),
                    3 => format!("UPDATE t SET id = {new} WHERE id = {id}"),
                    // Two rows change places, which only a transaction shows whole.
                    4 => format!("BEGIN; UPDATE t SET a = -{new} WHERE id = {id}; UPDATE t SET a = {id} WHERE id = {}; UPDATE t SET a = {new} WHERE id = {id}; COMMIT", id + 1),
                    _ => format!("BEGIN; UPDATE t SET a = {new} WHERE id < 40 AND id > 30; ROLLBACK"),
                };
                let at = Instant::now();
                for line in c.run(&sql).await.lines() {
                    assert!(line.starts_with("ok") || line.starts_with("1062 ") || line.starts_with("1213 "), "{sql}: {line}");
                }
                c.run("ROLLBACK").await;
                slowest = slowest.max(at.elapsed());
                done.fetch_add(1, Relaxed);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            slowest
        }));
    }
    Writers { stop, done, all }
}

impl Writers {
    async fn stop(self) -> Duration {
        self.stop.store(true, Relaxed);
        let mut slowest = Duration::ZERO;
        for w in self.all {
            slowest = slowest.max(w.await.unwrap());
        }
        slowest
    }
}

/// Every index has the rows that the table has.
async fn agrees(c: &mut Client, indexes: &[&str]) {
    // From an index's entries alone: also those of rows that are gone.
    let of = |hint: String| format!("SELECT COUNT(*), SUM(CRC32(CONCAT_WS(':', id, a))) FROM t {hint}");
    let all = c.run(&of("USE INDEX ()".into())).await;
    for i in indexes {
        assert_eq!(c.run(&of(format!("FORCE INDEX ({i})"))).await, all, "by {i}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_table_is_written_while_it_is_altered() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    table(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a BIGINT, b VARCHAR(20), KEY other (b))").await;
    let w = writers(&s).await;
    for (sql, indexes) in [
        ("ALTER TABLE t ADD KEY ka (a), LOCK=NONE", vec!["ka"]),
        ("CREATE INDEX kab ON t (a DESC, b) ALGORITHM=INPLACE LOCK=NONE", vec!["ka", "kab"]),
        ("ALTER TABLE t DROP KEY ka, ADD COLUMN c INT NOT NULL DEFAULT 7, ADD KEY kc (a, c)", vec!["kab", "kc"]),
        ("ALTER TABLE t MODIFY id BIGINT NOT NULL", vec!["kab", "kc"]),
        ("ALTER TABLE t MODIFY a DECIMAL(20, 0), ADD COLUMN g BIGINT AS (a * 2) STORED, ADD KEY kg (g, a)", vec!["kab", "kc"]),
        ("ALTER TABLE t DROP PRIMARY KEY, ADD PRIMARY KEY (id, c), LOCK=NONE", vec!["kab", "kc"]),
    ] {
        let before = w.done.load(Relaxed);
        let out = c.run(sql).await;
        assert!(out.starts_with("ok"), "{sql}: {out}");
        let meanwhile = w.done.load(Relaxed) - before;
        assert!(meanwhile > 0, "nobody wrote during {sql}");
        // A moment of rest shows what there is.
        c.run("LOCK TABLES t READ").await;
        agrees(&mut c, &indexes).await;
        c.run("UNLOCK TABLES").await;
    }
    w.stop().await;
    assert_eq!(c.run("SELECT COUNT(*) FROM t WHERE g <> a * 2 OR c <> 7").await, "0");
    assert_eq!(c.run("CHECK TABLE t").await, "test.t|check|status|OK");
}

/// An index over arrays has an entry for each element of the rows that writers change while it's made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_index_over_arrays_is_made_beside_writers() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    table(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a INT, b VARCHAR(20))").await;
    let w = writers(&s).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let said = c.run("ALTER TABLE t ADD KEY z ((CAST(JSON_ARRAY(ABS(a) % 50, id % 50, id % 50) AS UNSIGNED ARRAY)))").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    w.stop().await;
    let ask = |hint: &str| format!("SELECT COUNT(*), SUM(id) FROM t {hint} WHERE 7 MEMBER OF (JSON_ARRAY(ABS(a) % 50, id % 50, id % 50))");
    let (by, without) = (c.run(&ask("FORCE INDEX (z)")).await, c.run(&ask("USE INDEX ()")).await);
    let (plan, checked) = (c.run(&format!("EXPLAIN {}", ask("FORCE INDEX (z)"))).await, c.run("CHECK TABLE t").await);
    assert!(said.starts_with("ok") && by == without && plan.contains("|z|") && checked.contains("|OK"), "{said}\n{by}\n{without}\n{plan}\n{checked}");
}

/// Rows without a key of their own keep their numbers, and the next rows get others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_table_without_a_key_is_copied_beside_its_writers() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    table(&mut c, "CREATE TABLE t (id INT, a BIGINT, b VARCHAR(20), KEY ki (id, a))").await;
    let w = writers(&s).await;
    assert_eq!(c.run("ALTER TABLE t MODIFY a DECIMAL(20, 0)").await.split(' ').next(), Some("ok"));
    c.run("LOCK TABLES t READ").await;
    agrees(&mut c, &["ki"]).await;
    c.run("UNLOCK TABLES").await;
    w.stop().await;
    let before = c.run("SELECT COUNT(*) FROM t").await.parse::<u64>().unwrap();
    c.run("INSERT INTO t VALUES (-1, 1, 'x'), (-1, 1, 'x')").await;
    assert_eq!(c.run("SELECT COUNT(*) FROM t").await, (before + 2).to_string());
    // Whoever says that writers are to wait gets that, and a key that is no key fails.
    assert!(c.run("ALTER TABLE t ADD PRIMARY KEY (id), LOCK=SHARED").await.starts_with("1062 Duplicate entry '"));
    assert_eq!(c.run("SELECT COUNT(*) FROM t FORCE INDEX (ki) WHERE id = -1").await, "2");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_unique_index_is_made_or_not_at_all() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    table(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a BIGINT, b VARCHAR(20))").await;
    // Values go from row to row all the time, and no two rows ever have one: it is no duplicate.
    let stop = Arc::new(AtomicBool::new(false));
    let movers: Vec<_> = {
        let mut all = Vec::new();
        for w in 0..3u64 {
            let (mut c, stop) = (s.connect(Some("test")).await, stop.clone());
            all.push(tokio::spawn(async move {
                let mut n = w + 1;
                while !stop.load(Relaxed) {
                    n = n * 48_271 % 2_147_483_647;
                    let id = (n % 5_000) * 3 + w + 1;
                    let other = id + 3;
                    let sql = format!("BEGIN; SELECT a INTO @x FROM t WHERE id = {id} FOR UPDATE; SELECT a INTO @y FROM t WHERE id = {other} FOR UPDATE; UPDATE t SET a = -{id} WHERE id = {id}; UPDATE t SET a = @x WHERE id = {other}; UPDATE t SET a = @y WHERE id = {id}; COMMIT");
                    let out = c.run(&sql).await;
                    assert!(out.lines().all(|l| l.starts_with("ok")), "{out}");
                }
            }));
        }
        all
    };
    for n in 0..4 {
        assert_eq!(c.run(&format!("ALTER TABLE t ADD UNIQUE u{n} (a), LOCK=NONE")).await, "ok 0");
        assert!(c.run(&format!("SELECT COUNT(*) FROM t FORCE INDEX (u{n}) WHERE a > -100000")).await == "16384");
        assert_eq!(c.run(&format!("DROP INDEX u{n} ON t")).await, "ok 0");
    }
    stop.store(true, Relaxed);
    for m in movers {
        m.await.unwrap();
    }

    // Two rows with one value before it, and two that come to it meanwhile.
    c.run("UPDATE t SET a = 5 WHERE id = 9000; UPDATE t SET a = 5 WHERE a = 5 OR id = 9001").await;
    assert_eq!(c.run("ALTER TABLE t ADD UNIQUE u (a)").await, "1062 Duplicate entry '5' for key 't.u'");
    c.run("UPDATE t SET a = 1000000 + id").await;
    let mut other = s.connect(Some("test")).await;
    let late = tokio::spawn(async move {
        loop {
            // It is refused once the index is there.
            let out = other.run("UPDATE t SET a = 7 WHERE id IN (100, 200)").await;
            if out.starts_with("1062") || other.run("SELECT COUNT(*) FROM t WHERE a = 7").await == "2" {
                return out;
            }
        }
    });
    let made = c.run("ALTER TABLE t ADD UNIQUE u (a)").await;
    let late = late.await.unwrap();
    assert!(made == "ok 0" && late.starts_with("1062") || made == "1062 Duplicate entry '7' for key 't.u'" && late.starts_with("ok"), "{made} and {late}");
    // What was left of the attempt is gone, and the next one succeeds.
    c.run("UPDATE t SET a = 1000000 + id").await;
    assert!(matches!(&*c.run("ALTER TABLE t ADD UNIQUE u9 (a)").await, "ok 0"));
    assert_eq!(c.run("SELECT COUNT(*) FROM t FORCE INDEX (u9) WHERE a > 0").await, "16384");
}

/// A writer that isn't over holds up the beginning and the end, as on the real server, and nothing between.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_alter_that_is_killed_leaves_the_table_as_it_was() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    table(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a BIGINT, b VARCHAR(20))").await;
    let mut ddl = s.connect(Some("test")).await;
    let id = ddl.run("SELECT CONNECTION_ID()").await;
    let shown = other.run("SHOW CREATE TABLE t").await;
    let altered = tokio::spawn(async move { ddl.run("ALTER TABLE t ADD KEY ka (a)").await });
    // A transaction that began beside it: the end waits for that one.
    while other.run(&format!("SELECT COUNT(*) FROM performance_schema.metadata_locks WHERE OBJECT_NAME = 't' AND LOCK_TYPE = 'SHARED_READ' AND OWNER_THREAD_ID = {id}")).await == "0" {
        assert!(!altered.is_finished(), "it was over before anybody could look");
        tokio::task::yield_now().await;
    }
    c.run("BEGIN; UPDATE t SET a = 0 WHERE id = 3").await;
    while other.run("SELECT COUNT(*) FROM performance_schema.metadata_locks WHERE LOCK_STATUS = 'PENDING'").await == "0" {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    other.run(&format!("KILL QUERY {id}")).await;
    assert!(altered.await.unwrap().starts_with("1317 "));
    assert_eq!(c.run("UPDATE t SET a = -1 WHERE id = 4; COMMIT").await, "ok 1\nok 0");
    assert_eq!(other.run("SHOW CREATE TABLE t").await, shown);
    assert_eq!(c.run("ALTER TABLE t ADD KEY ka (a)").await, "ok 0");
    assert_eq!(c.run("SELECT id FROM t FORCE INDEX (ka) WHERE a <= 0").await, "4\n3");
}

/// The connection that alters goes in the middle, and then the node. What it had made is nobody's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_alter_that_never_ended_is_begun_again() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    table(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a BIGINT, b VARCHAR(20))").await;
    for sql in ["ALTER TABLE t ADD UNIQUE ka (a)", "ALTER TABLE t MODIFY a DECIMAL(20, 0)"] {
        let mut ddl = s.connect(Some("test")).await;
        let id = ddl.run("SELECT CONNECTION_ID()").await;
        let altered = tokio::spawn(async move { ddl.run(sql).await });
        while c.run(&format!("SELECT COUNT(*) FROM performance_schema.metadata_locks WHERE OBJECT_NAME = 't' AND LOCK_TYPE = 'SHARED_READ' AND OWNER_THREAD_ID = {id}")).await == "0" {
            assert!(!altered.is_finished(), "it was over before anybody could look");
            tokio::task::yield_now().await;
        }
        altered.abort();
        assert!(altered.await.unwrap_err().is_cancelled());
        // Nobody else is held up, or notes anything any more.
        assert_eq!(c.run("UPDATE t SET a = a + 100000 WHERE id < 100").await, "ok 99");
    }
    drop(c);
    let s = s.restart().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("ALTER TABLE t ADD UNIQUE ka (a)").await, "ok 0");
    assert_eq!(c.run("ALTER TABLE t MODIFY a DECIMAL(20, 0)").await, "ok 16384");
    agrees(&mut c, &["ka"]).await;
}

/// What 8.4.13 answers.
#[tokio::test]
async fn algorithm_and_lock_are_honoured_or_refused() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE p (id INT PRIMARY KEY); CREATE TABLE t (id INT PRIMARY KEY, a INT, b VARCHAR(20), n INT, z INT NOT NULL DEFAULT 1, KEY ka (a), KEY kn (n)); INSERT INTO t VALUES (1, 1, 'a', 1, 1)").await;
    let no = |what: &str, other: &str| format!("1845 {what} is not supported for this operation. Try {other}.");
    let because = |what: &str, why: &str, other: &str| format!("1846 {what} is not supported. Reason: {why}. Try {other}.");
    let (instant, inplace, none) = ("ALGORITHM=INSTANT", "ALGORITHM=INPLACE", "LOCK=NONE");
    let (either, copy, shared) = ("ALGORITHM=COPY/INPLACE", "ALGORITHM=COPY", "LOCK=SHARED");
    for (change, is) in [
        ("ADD i1 INT, ALGORITHM=INSTANT", "ok 0".to_string()),
        ("ADD i2 INT, ALGORITHM=INPLACE, LOCK=NONE", "ok 0".into()),
        ("ADD i3 INT, ALGORITHM=COPY", "ok 1".into()),
        ("ADD i4 INT, ALGORITHM=INSTANT, LOCK=NONE", "1221 Incorrect usage of ALGORITHM=INSTANT and LOCK=NONE/SHARED/EXCLUSIVE".into()),
        ("ADD i5 INT, LOCK=EXCLUSIVE", "ok 0".into()),
        ("ADD i6 INT, ALGORITHM=COPY, LOCK=NONE", because(none, "COPY algorithm requires a lock", shared)),
        ("ADD i7 INT DEFAULT (1+1), ALGORITHM=INPLACE", no(inplace, copy)),
        ("ADD i7 INT DEFAULT (1+1), LOCK=NONE", no(none, shared)),
        ("ADD i8 INT AS (a+1) STORED, LOCK=NONE", no(none, shared)),
        ("DROP i1, ALGORITHM=INSTANT", "ok 0".into()),
        ("DROP a, ALGORITHM=INSTANT", no(instant, either)),
        ("ADD KEY k1 (b), ALGORITHM=INSTANT", no(instant, either)),
        ("ADD KEY k1 (b), ALGORITHM=INPLACE, LOCK=NONE", "ok 0".into()),
        ("ADD KEY k2 (b), ALGORITHM=COPY", "ok 1".into()),
        ("ADD FULLTEXT f1 (b), LOCK=NONE", because(none, "Fulltext index creation requires a lock", shared)),
        ("DROP KEY k2, ALGORITHM=INSTANT", no(instant, either)),
        ("DROP KEY k2, ALGORITHM=INPLACE, LOCK=NONE", "ok 0".into()),
        ("DROP KEY k1", "ok 0".into()),
        ("MODIFY a BIGINT, ALGORITHM=INSTANT", because(instant, "Need to rebuild the table to change column type", either)),
        ("MODIFY a BIGINT, ALGORITHM=INPLACE", because(inplace, "Cannot change column type INPLACE", copy)),
        ("MODIFY a BIGINT, LOCK=NONE", because(none, "Cannot change column type INPLACE", shared)),
        ("MODIFY a BIGINT, LOCK=SHARED", "ok 1".into()),
        ("MODIFY b VARCHAR(40), ALGORITHM=INSTANT", no(instant, either)),
        ("MODIFY b VARCHAR(40), ALGORITHM=INPLACE", "ok 0".into()),
        ("MODIFY b VARCHAR(300), ALGORITHM=INPLACE", because(inplace, "Cannot change column type INPLACE", copy)),
        ("MODIFY b VARCHAR(40) COLLATE utf8mb4_bin, ALGORITHM=INSTANT", "ok 0".into()),
        ("MODIFY n INT NOT NULL, ALGORITHM=INSTANT", no(instant, either)),
        ("MODIFY n INT NOT NULL, ALGORITHM=INPLACE, LOCK=NONE", "ok 0".into()),
        ("MODIFY n INT NOT NULL AFTER id, ALGORITHM=INSTANT", no(instant, either)),
        ("RENAME COLUMN n TO m, ALGORITHM=INSTANT", "ok 0".into()),
        ("ALTER m SET DEFAULT 5, ALGORITHM=INSTANT", "ok 0".into()),
        ("RENAME INDEX kn TO km, ALGORITHM=INSTANT", no(instant, either)),
        ("COMMENT='x', ALGORITHM=INSTANT", no(instant, either)),
        ("DROP PRIMARY KEY, ALGORITHM=INPLACE", because(inplace, "Dropping a primary key is not allowed without also adding a new primary key", copy)),
        ("DROP PRIMARY KEY, ADD PRIMARY KEY (id, z), ALGORITHM=INPLACE, LOCK=NONE", "ok 0".into()),
        ("ADD FOREIGN KEY (z) REFERENCES p (id), LOCK=NONE", because(none, "Adding foreign keys needs foreign_key_checks=OFF", shared)),
        ("ADD CHECK (id > 0), ALGORITHM=INPLACE", no(inplace, copy)),
        ("ADD CHECK (id > 0), LOCK=NONE", because(none, "COPY algorithm requires a lock", shared)),
        ("ADD CONSTRAINT ck CHECK (id > 0) NOT ENFORCED, ALGORITHM=INSTANT", "ok 0".into()),
        ("LOCK=NONE", "1845 LOCK=NONE/SHARED is not supported for this operation. Try LOCK=EXCLUSIVE.".into()),
        ("ALGORITHM=INPLACE", "ok 0".into()),
    ] {
        assert_eq!(c.run(&format!("ALTER TABLE t {change}")).await, is, "{change}");
    }
    assert_eq!(c.run("CREATE INDEX q ON t (b) ALGORITHM=INSTANT").await, no(instant, either));
    assert_eq!(c.run("CREATE INDEX q ON t (b) ALGORITHM=COPY LOCK=NONE").await, because(none, "COPY algorithm requires a lock", shared));
    assert_eq!(c.run("CREATE INDEX q ON t (b) ALGORITHM=INPLACE LOCK=NONE").await, "ok 0");
    assert_eq!(c.run("DROP INDEX q ON t ALGORITHM=INSTANT").await, no(instant, either));
    assert_eq!(c.run("DROP INDEX q ON t LOCK=NONE").await, "ok 0");
    assert_eq!(c.run("SELECT * FROM t").await, "1|1|a|1|1|NULL|NULL|NULL");
}

/// What 8.4.13 answers.
#[tokio::test]
async fn a_temporary_table_is_altered_and_the_one_it_hides_is_not() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (x INT); INSERT INTO t VALUES (1); CREATE TEMPORARY TABLE tt (id INT AUTO_INCREMENT PRIMARY KEY, a INT); INSERT INTO tt (a) VALUES (2), (3)").await;
    for (sql, is) in [
        ("ALTER TABLE tt ADD b INT DEFAULT 4, ADD KEY (a)", "ok 2"),
        ("ALTER TABLE tt ADD c INT, ALGORITHM=INSTANT", "1845 ALGORITHM=INSTANT is not supported for this operation. Try ALGORITHM=COPY."),
        ("ALTER TABLE tt ADD c INT, ALGORITHM=INPLACE", "1845 ALGORITHM=INPLACE is not supported for this operation. Try ALGORITHM=COPY."),
        ("ALTER TABLE tt ADD UNIQUE (b)", "1062 Duplicate entry '4' for key 'tt.b'"),
        ("ALTER TABLE tt RENAME TO tu", "ok 0"),
        ("INSERT INTO tu (a) VALUES (9)", "ok 1 id 3"),
        ("SELECT * FROM tu", "1|2|4\n2|3|4\n3|9|4"),
        ("CREATE INDEX i ON tu (b)", "ok 3"),
        ("ALTER TABLE tu RENAME TO t", "ok 0"),
        ("SELECT id FROM t FORCE INDEX (i) WHERE b = 4 AND id > 2", "3"),
        ("RENAME TABLE t TO tq", "ok 0"),
        ("ALTER TABLE t DROP b", "ok 3"),
        ("DROP TEMPORARY TABLE t", "ok 0"),
        ("SELECT * FROM t", "1146 Table 'test.t' doesn't exist"),
        ("SELECT * FROM tq", "1"),
    ] {
        assert_eq!(c.run(sql).await, is, "{sql}");
    }
}

/// Keys of rows and index entries by table and index, and the notes about unfinished ones.
async fn keys(s: &Server) -> (std::collections::BTreeMap<Vec<u8>, usize>, usize) {
    let tx = s.engine.stored().begin(Default::default()).unwrap();
    let (mut tables, mut notes) = (std::collections::BTreeMap::new(), 0);
    for first in [7u8, 10, 16] {
        let mut rows = tx.scan(kv_store::Span::prefix(vec![first]).into(), Default::default()).unwrap();
        loop {
            let b = rows.next_batch().await.unwrap();
            if b.is_empty() {
                break;
            }
            for (k, _) in b.iter() {
                match first {
                    16 => *tables.entry(k[1..9].to_vec()).or_default() += 1,
                    _ => notes += 1,
                }
            }
        }
    }
    (tables, notes)
}

/// CHECK TABLE reads the rows and the indexes: an entry that is missing or another one is told of.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_finds_an_index_that_lost_an_entry() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, a INT, b VARCHAR(20), KEY a (a), UNIQUE KEY b (b, a)); INSERT INTO t VALUES (1, 5, 'x'), (2, NULL, 'y'), (3, 5, NULL)").await;
    assert_eq!(c.run("CHECK TABLE t").await, "test.t|check|status|OK");
    let tx = s.engine.stored().begin(Default::default()).unwrap();
    let mut rows = tx.scan(kv_store::Span::prefix(vec![16]).into(), Default::default()).unwrap();
    let mut entries: std::collections::BTreeMap<Vec<u8>, Vec<bytes::Bytes>> = Default::default();
    loop {
        let b = rows.next_batch().await.unwrap();
        if b.is_empty() {
            break;
        }
        b.iter().for_each(|(k, _)| entries.entry(k[1..9].to_vec()).or_default().push(k.to_vec().into()));
    }
    // The rows, and then the two indexes, the unique one first.
    let its: Vec<_> = entries.into_values().filter(|e| e.len() == 3).collect();
    let its = &its[its.len() - 3..];
    tx.load(its[1][0].clone(), None).await.unwrap();
    tx.load(its[2][0].clone(), Some(bytes::Bytes::from_static(&[0, 0, 9]))).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(c.run("CHECK TABLE t").await, "test.t|check|Warning|InnoDB: Index 'b' contains 2 entries, should be 3.\ntest.t|check|Warning|InnoDB: Index 'a' has entries that aren't those of the rows.\ntest.t|check|error|Corrupt");
}

/// A row whose document can't be read: CHECK TABLE tells of it, and it can be deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_with_a_damaged_document_can_be_deleted() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, a INT, j JSON, KEY a (a)); CREATE TABLE kid (id INT PRIMARY KEY, t INT, FOREIGN KEY (t) REFERENCES t (id) ON DELETE CASCADE); CREATE TABLE log (id INT)").await;
    c.run("INSERT INTO t VALUES (1, 5, '[77]'), (2, 6, '[77]'), (3, 7, '[77]'), (4, 8, '[1]'), (5, 9, '[77]'); INSERT INTO kid VALUES (1, 1), (2, 2), (3, 2)").await;
    let tx = s.engine.stored().begin(Default::default()).unwrap();
    let mut rows = tx.scan(kv_store::Span::prefix(vec![16]).into(), Default::default()).unwrap();
    let mut damaged = 0;
    loop {
        let b = rows.next_batch().await.unwrap();
        if b.is_empty() {
            break;
        }
        for (k, v) in b.iter() {
            // An array of one, of the number 77.
            if let Some(at) = v.windows(4).position(|w| w == [8, 1, 3, 77]) {
                let mut v = v.to_vec();
                v[at] = 99;
                tx.load(k.to_vec().into(), Some(v.into())).await.unwrap();
                damaged += 1;
            }
        }
    }
    tx.commit().await.unwrap();
    assert_eq!(damaged, 4);
    assert_eq!(c.run("CHECK TABLE t").await, "test.t|check|Warning|InnoDB: 4 of 5 rows can't be read.\ntest.t|check|error|Corrupt");
    assert!(c.run("SELECT * FROM t WHERE id = 1").await.starts_with("1712 "));
    assert!(c.run("DELETE FROM t WHERE id = 1 AND j IS NOT NULL").await.starts_with("1712 "));
    assert_eq!(c.run("DELETE FROM t WHERE id = 1").await, "ok 1");
    assert_eq!(c.run("DELETE FROM t WHERE a > 8 ORDER BY a DESC LIMIT 1").await, "ok 1");
    // The join finds the row twice, and its children go with it: 1 is what MySQL counts.
    assert_eq!(c.run("DELETE t, kid FROM t JOIN kid ON kid.t = t.id WHERE t.a = 6").await, "ok 1");
    // A trigger may read all of the row.
    c.run("CREATE TRIGGER gone AFTER DELETE ON t FOR EACH ROW INSERT INTO log VALUES (OLD.id)").await;
    assert!(c.run("DELETE FROM t WHERE id = 3").await.starts_with("1712 "));
    c.run("DROP TRIGGER gone").await;
    assert_eq!(c.run("DELETE FROM t WHERE id = 3").await, "ok 1");
    assert_eq!(c.run("CHECK TABLE t").await, "test.t|check|status|OK");
    assert_eq!(c.run("SELECT * FROM t; SELECT COUNT(*) FROM kid").await, "4|8|[1]\n0");
}

/// Whatever ends an ALTER, and whenever, nothing of it stays stored: not in the store's keys and not in the bytes
/// that are paid for. An error or KILL clears up at once, what a node that is gone left goes when the database is
/// loaded next, though nobody alters anything again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_alter_that_ends_early_leaves_nothing_stored() {
    let small = kv_store::StoreOptions { memtable_bytes: 256 << 10, table_bytes: 128 << 10, tx_memory: 256 << 10, ..Default::default() };
    let mut s = Server::on(|_| {}, small).await;
    let mut c = s.connect(Some("test")).await;
    table(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a BIGINT, b VARCHAR(20))").await;
    c.0.end().await;
    let before;
    (s, before) = s.stored_bytes().await;
    assert!(before > 100 << 10, "{before} bytes");
    for sql in ["ALTER TABLE t ADD KEY ka (a, b)", "ALTER TABLE t MODIFY a DECIMAL(20, 0)"] {
        for (at_the_end, dies) in [(false, true), (true, true), (false, false), (true, false)] {
            let what = format!("{sql}, {} {}", if at_the_end { "all of it made" } else { "at the beginning" }, if dies { "the node is gone" } else { "KILL" });
            let mut ddl = s.connect(Some("test")).await;
            let (mut holder, mut look) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
            let id = ddl.run("SELECT CONNECTION_ID()").await;
            let altered = tokio::spawn(async move {
                let out = ddl.run(sql).await;
                ddl.0.end().await;
                out
            });
            while look.run(&format!("SELECT COUNT(*) FROM performance_schema.metadata_locks WHERE OBJECT_NAME = 't' AND LOCK_TYPE = 'SHARED_READ' AND OWNER_THREAD_ID = {id}")).await == "0" {
                assert!(!altered.is_finished(), "{what}: over before anybody could look");
                tokio::task::yield_now().await;
            }
            if at_the_end {
                // A transaction holds up its last step.
                holder.run("BEGIN; UPDATE t SET b = b WHERE id = 3").await;
                while look.run("SELECT COUNT(*) FROM performance_schema.metadata_locks WHERE LOCK_STATUS = 'PENDING'").await == "0" {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                assert!(keys(&s).await.1 > 0, "{what}: it is noted");
            }
            if dies {
                s = s.dies().await;
                altered.abort();
                // Anybody comes, and wants something else.
                let mut c = s.connect(Some("test")).await;
                assert_eq!(c.run("SELECT COUNT(*) FROM t").await, "16384", "{what}");
                c.0.end().await;
                let began = Instant::now();
                while keys(&s).await.1 > 0 {
                    assert!(began.elapsed() < Duration::from_secs(20), "{what}: nobody clears up");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            } else {
                look.run(&format!("KILL QUERY {id}")).await;
                assert!(altered.await.unwrap().starts_with("1317 "), "{what}");
                holder.run("ROLLBACK").await;
                holder.0.end().await;
                look.0.end().await;
            }
            let (tables, notes) = keys(&s).await;
            assert_eq!((tables.values().copied().collect::<Vec<_>>(), notes), (vec![16384], 0), "{what}: one table with one index");
            let now;
            (s, now) = s.stored_bytes().await;
            assert!(now < before + before / 4, "{what}: {before} bytes before, {now} after");
        }
    }
    // And one that ends well leaves the new table alone.
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("ALTER TABLE t MODIFY a DECIMAL(20, 0)").await, "ok 16384");
    c.0.end().await;
    assert_eq!(keys(&s).await.0.values().copied().collect::<Vec<_>>(), [16384]);
    let now;
    (s, now) = s.stored_bytes().await;
    assert!(now < before + before / 2, "after an ALTER: {before} bytes before, {now} after");
    let mut c = s.connect(Some("test")).await;
    c.run("DROP TABLE t").await;
    c.0.end().await;
    let now;
    (_, now) = s.stored_bytes().await;
    assert!(now < before / 4, "after DROP TABLE: {before} bytes before, {now} after");
}

/// Several begin at once in a database that was just loaded: none takes another's for leftovers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_alters_of_a_database_do_not_clear_each_other_up() {
    let mut s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    table(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a BIGINT, b VARCHAR(20))").await;
    c.run("CREATE TABLE t2 LIKE t; INSERT INTO t2 SELECT * FROM t; CREATE TABLE t3 LIKE t; INSERT INTO t3 SELECT * FROM t").await;
    c.0.end().await;
    for turn in 0..4 {
        s = s.restart().await;
        let mut all = Vec::new();
        for t in ["t", "t2", "t3"] {
            let mut c = s.connect(Some("test")).await;
            all.push(tokio::spawn(async move {
                let out = c.run(&format!("ALTER TABLE {t} ADD KEY k{turn} (a)")).await;
                let found = c.run(&format!("SELECT COUNT(*) FROM {t} FORCE INDEX (k{turn}) WHERE a > 0")).await;
                c.0.end().await;
                (out, found)
            }));
        }
        for a in all {
            assert_eq!(a.await.unwrap(), ("ok 0".to_string(), "16384".to_string()));
        }
    }
}

/// A copy goes on counting where the table was, also when the node is gone right after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_and_its_counter_are_one_commit() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE n (id INT AUTO_INCREMENT PRIMARY KEY, a INT); INSERT INTO n (a) VALUES (1), (2), (3); DELETE FROM n WHERE id = 3; ALTER TABLE n MODIFY a BIGINT").await;
    let s = s.dies().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("INSERT INTO n (a) VALUES (4)").await, "ok 1 id 4");
}

/// A snapshot from before an ALTER has the rows it had, or says that it can't: never a row committed after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_from_before_an_alter() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    for (alter, columns) in [
        ("ENGINE = InnoDB", "id, a, b"), ("ADD COLUMN c INT DEFAULT 7", "id, a, b, 7"), ("DROP COLUMN b", "id, a, 'x'"),
        ("ADD KEY (a)", "id, a, b"), ("MODIFY a BIGINT", "id, a, b"), ("ORDER BY a", "id, a, b"),
    ] {
        other.run("DROP TABLE IF EXISTS e; CREATE TABLE e (id INT PRIMARY KEY, a INT, b VARCHAR(5)); INSERT INTO e VALUES (1, 10, 'x'), (2, 20, 'x')").await;
        c.run("START TRANSACTION WITH CONSISTENT SNAPSHOT").await;
        other.run("INSERT INTO e VALUES (3, 30, 'x'); UPDATE e SET a = 11 WHERE id = 1; DELETE FROM e WHERE id = 2").await;
        let altered = other.run(&format!("ALTER TABLE e {alter}")).await;
        assert!(altered.starts_with("ok"), "{alter}: {altered}");
        let listed = columns.replace(", 7", ", c");
        let seen = c.run(&format!("SELECT {listed} FROM e ORDER BY id")).await;
        let rows = ["1|10|x", "2|20|x"].map(|r| if columns.ends_with('7') { format!("{r}|7") } else { r.into() }).join("\n");
        assert!(seen == rows || seen.starts_with("1412 "), "{alter}: {seen}");
        c.run("COMMIT").await;
        assert_eq!(c.run("SELECT id, a FROM e ORDER BY id").await, "1|11\n3|30", "{alter}, afterwards");
    }
}

/// Loading a database and reading from it writes nothing, whatever is looked for at its beginning. (The first time
/// what was counted of the new rows may still be stored.)
#[tokio::test]
async fn a_wake_that_only_reads_writes_nothing() {
    let mut s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    table(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a BIGINT, b VARCHAR(20))").await;
    c.0.end().await;
    let mut puts = Vec::new();
    for _ in 0..4 {
        s = s.restart().await;
        let before = s.log.stats();
        let mut c = s.connect(Some("test")).await;
        assert_eq!(c.run("SELECT a FROM t WHERE id = 77").await.lines().count(), 1);
        c.0.end().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        s = s.restart().await;
        let after = s.log.stats();
        println!("{} puts, {} gets", after.puts - before.puts, after.gets - before.gets);
        puts.push(after.puts - before.puts);
    }
    assert_eq!(puts[1..], [0, 0, 0], "{puts:?}");
}
