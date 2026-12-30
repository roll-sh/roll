//! `LOAD DATA LOCAL INFILE` through a connection. What is expected here is what the real 8.4.13 answered for the
//! same file, but for the order of a row's warnings.

#[path = "compat/ours.rs"]
mod ours;
#[path = "compat/target.rs"]
#[allow(dead_code)]
mod target;

use futures::StreamExt;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, Row};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

async fn load(c: &mut Conn, file: &'static str, sql: &str) -> String {
    // In pieces, wherever they end.
    let pieces: Vec<_> = file.as_bytes().chunks(7).map(|b| Ok(b.to_vec().into())).collect();
    c.set_infile_handler(async move { Ok(futures::stream::iter(pieces).boxed()) });
    match c.query_drop(sql).await {
        Ok(()) => c.info().to_string(),
        Err(mysql_async::Error::Server(e)) => format!("{} {}", e.code, e.message),
        Err(e) => panic!("{e}"),
    }
}

async fn rows(c: &mut Conn, sql: &str) -> Vec<String> {
    let rows: Vec<Row> = c.query(sql).await.unwrap();
    rows.into_iter().map(|r| r.unwrap().iter().map(|v| match v {
        mysql_async::Value::NULL => "NULL".into(),
        mysql_async::Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        v => format!("{v:?}"),
    }).collect::<Vec<_>>().join("|")).collect()
}

const CSV: &str = "id,name,price,born\n1,\"Ada, \"\"the first\"\"\",1.50,2020-01-02\n2,Zoë,x,2020-13-45\n2,twice,3,\n3,NULL,\\N,2021-01-01\n4,short\n5,long,1,2020-01-01,more\n";

#[tokio::test(flavor = "multi_thread")]
async fn a_clients_file_becomes_rows() {
    let server = ours::Server::start().await;
    let mut c = Conn::new(Opts::from_url(&server.url).unwrap()).await.unwrap();
    for sql in [
        "CREATE DATABASE lq DEFAULT CHARACTER SET utf8mb4", "USE lq",
        "CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, name VARCHAR(10) NOT NULL, price DECIMAL(5,2), born DATE, up VARCHAR(30) AS (UPPER(name)), note VARCHAR(20) DEFAULT 'none')",
    ] {
        c.query_drop(sql).await.unwrap();
    }
    let csv = "LOAD DATA LOCAL INFILE 'x.csv' INTO TABLE t CHARACTER SET utf8mb4 FIELDS TERMINATED BY ',' OPTIONALLY ENCLOSED BY '\"' IGNORE 1 LINES (id, name, price, born)";
    assert_eq!(load(&mut c, CSV, csv).await, "Records: 6  Deleted: 0  Skipped: 1  Warnings: 9");
    let mut warnings = rows(&mut c, "SHOW WARNINGS").await;
    warnings.sort();
    assert_eq!(warnings, [
        "Warning|1062|Duplicate entry '2' for key 't.PRIMARY'",
        "Warning|1261|Row 5 doesn't contain data for all columns",
        "Warning|1261|Row 5 doesn't contain data for all columns",
        "Warning|1262|Row 6 was truncated; it contained more data than there were input columns",
        "Warning|1263|Column set to default value; NULL supplied to NOT NULL column 'name' at row 4",
        "Warning|1265|Data truncated for column 'born' at row 2",
        "Warning|1265|Data truncated for column 'born' at row 3",
        "Warning|1265|Data truncated for column 'name' at row 1",
        "Warning|1366|Incorrect decimal value: 'x' for column 'price' at row 2",
    ]);
    assert_eq!(rows(&mut c, "SELECT * FROM t").await, [
        "1|Ada, \"the |1.50|2020-01-02|ADA, \"THE |none", "2|Zoë|0.00|0000-00-00|ZOË|none", "3||NULL|2021-01-01||none", "4|short|NULL|NULL|SHORT|none", "5|long|1.00|2020-01-01|LONG|none",
    ]);
    // An error leaves none of the file, and the connection goes on.
    let set = csv.replace("INTO TABLE", "REPLACE INTO TABLE").replace("(id, name, price, born)", "(id, @n, @p, @d) SET name = CONCAT('v', LEFT(@n, 3)), price = NULLIF(@p, 'x') + 1, note = @d");
    assert_eq!(load(&mut c, CSV, &set).await, "1048 Column 'name' cannot be null");
    assert_eq!(rows(&mut c, "SELECT note FROM t WHERE note <> 'none'").await, [""; 0]);
    let set = set.replace("LEFT(@n, 3)", "COALESCE(LEFT(@n, 3), '-')");
    assert_eq!(load(&mut c, "id\n5,five,2,x\n6,six,x\n", &set).await, "Records: 2  Deleted: 1  Skipped: 0  Warnings: 0");
    assert_eq!(rows(&mut c, "SELECT id, name, price, note FROM t WHERE id > 4").await, ["5|vfiv|3.00|x", "6|vsix|NULL|NULL"]);

    let tsv = "LOAD DATA LOCAL INFILE 'x.tsv' INTO TABLE t (id, name)";
    assert_eq!(load(&mut c, "7\tseven\n8\t\\N\n", tsv).await, "Records: 2  Deleted: 0  Skipped: 0  Warnings: 1");
    assert_eq!(load(&mut c, "7\tseven\n8\t\\N\n", tsv).await, "Records: 2  Deleted: 0  Skipped: 2  Warnings: 3");
    assert_eq!(load(&mut c, "", tsv).await, "Records: 0  Deleted: 0  Skipped: 0  Warnings: 0");
    assert_eq!(load(&mut c, "", &tsv.replace("name", "nope")).await, "1054 Unknown column 'nope' in 'field list'");
    assert_eq!(load(&mut c, "1\t2\n", "LOAD DATA LOCAL INFILE 'x' INTO TABLE nope").await, "1146 Table 'lq.nope' doesn't exist");
    assert!(load(&mut c, "", "LOAD DATA INFILE '/x' INTO TABLE t").await.starts_with("1045 "));
    assert_eq!(rows(&mut c, "SELECT id, name FROM t WHERE id > 6").await, ["7|seven", "8|"]);
}

/// Rows larger than a transaction keeps in memory, between small ones, and once more in place of those that are there.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_of_large_rows() {
    let dir = tempfile::tempdir().unwrap();
    let server = ours::Server::on([("root", "root", false)], kv_store::StoreOptions { spill_dir: Some(dir.path().into()), ..Default::default() }).await;
    let mut c = Conn::new(Opts::from_url(&server.url).unwrap()).await.unwrap();
    c.query_drop("USE test").await.unwrap();
    c.query_drop("CREATE TABLE big (id INT PRIMARY KEY, n INT, b LONGTEXT, KEY n (n))").await.unwrap();
    let mut x = 88172645463325252u64;
    let mut some = |size: usize| -> String {
        let noise: String = (0..size.min(1 << 20)).map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            char::from(b'a' + (x >> 40) as u8 % 26)
        }).collect();
        noise.repeat(size / (1 << 20) + 1)[..size].into()
    };
    for way in ["INTO", "REPLACE INTO"] {
        let file_of: Vec<String> = [10, 20 << 20, 300 << 10, 9 << 20, 0, 5 << 20].map(&mut some).into();
        let file: String = file_of.iter().enumerate().map(|(id, b)| format!("{id}\t{}\t{b}\n", id % 2)).collect();
        let pieces: Vec<_> = file.as_bytes().chunks(100_000).map(|b| Ok(b.to_vec().into())).collect();
        c.set_infile_handler(async move { Ok(futures::stream::iter(pieces).boxed()) });
        let way = way.replace("INTO", "INTO TABLE big");
        c.query_drop(format!("LOAD DATA LOCAL INFILE 'x' {way}")).await.unwrap();
        let mut want = Vec::new();
        for (id, b) in file_of.iter().enumerate() {
            let sum: String = c.exec_first("SELECT MD5(?)", (b,)).await.unwrap().unwrap();
            want.push(format!("{id}|{}|{}|{sum}", id % 2, b.len()));
        }
        assert_eq!(rows(&mut c, "SELECT id, n, LENGTH(b), MD5(b) FROM big ORDER BY id").await, want, "{way}");
        assert_eq!(rows(&mut c, "SELECT COUNT(*), SUM(LENGTH(b)) FROM big FORCE INDEX (n) WHERE n >= 0").await, rows(&mut c, "SELECT COUNT(*), SUM(LENGTH(b)) FROM big IGNORE INDEX (n)").await);
    }
}

/// What a trigger reads is of one moment for all rows of a statement, however many pieces it goes in by, while
/// others commit: at READ COMMITTED too, where each statement has its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_statement_in_pieces_reads_one_moment() {
    let server = ours::Server::start().await;
    let mut c = Conn::new(Opts::from_url(&server.url).unwrap()).await.unwrap();
    for sql in [
        "CREATE DATABASE o", "USE o", "CREATE TABLE now_ (id INT PRIMARY KEY, v INT)", "INSERT INTO now_ VALUES (1, 0)", "CREATE TABLE t (id INT PRIMARY KEY, v INT, s VARCHAR(4000))",
        "CREATE TRIGGER b BEFORE INSERT ON t FOR EACH ROW BEGIN DECLARE x INT; SELECT v INTO x FROM now_ WHERE id = 1; SET NEW.v = x; END",
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
    ] {
        c.query_drop(sql).await.unwrap();
    }
    let mut other = Conn::new(Opts::from_url(&server.url).unwrap()).await.unwrap();
    let writer = tokio::spawn(async move {
        loop {
            other.query_drop("UPDATE o.now_ SET v = v + 1").await.unwrap();
        }
    });
    let line = "x".repeat(150);
    let rows_of = |n: usize| (1..=n).map(|i| format!("({i},0,'{line}')")).collect::<Vec<_>>().join(",");
    c.query_drop(format!("INSERT INTO t VALUES {}", rows_of(1000))).await.unwrap();
    assert_eq!(rows(&mut c, "SELECT COUNT(*), COUNT(DISTINCT v) FROM t").await, ["1000|1"]);
    c.query_drop("DELETE FROM t").await.unwrap();
    // A file of 4.5 MB: it goes in by 2 MB.
    let line = "x".repeat(3000);
    let file: &'static str = Box::leak((1..=1500).map(|i| format!("{i}\t0\t{line}\n")).collect::<String>().into_boxed_str());
    let pieces: Vec<_> = file.as_bytes().chunks(64 << 10).map(|b| Ok(b.to_vec().into())).collect();
    c.set_infile_handler(async move { Ok(futures::stream::iter(pieces).boxed()) });
    c.query_drop("LOAD DATA LOCAL INFILE 'x' INTO TABLE t").await.unwrap();
    assert_eq!(rows(&mut c, "SELECT COUNT(*), COUNT(DISTINCT v) FROM t").await, ["1500|1"]);
    // The next statement has a moment of its own.
    c.query_drop("INSERT INTO t VALUES (0, 0, '')").await.unwrap();
    assert_eq!(rows(&mut c, "SELECT COUNT(DISTINCT v) FROM t").await, ["2"]);
    assert!(!writer.is_finished());
    writer.abort();
}

/// Who waits for a row that somebody has locked ends with KILL, whatever would write there. Nothing of the statement is left, what
/// its transaction did before is, and it goes on. (With `ROLL_COMPAT_URL` it asks that server: 8.4.13
/// passes it, with `local_infile` on.)
#[tokio::test(flavor = "multi_thread")]
async fn kill_ends_whoever_waits_to_write() {
    // Locked: the row 5, what it had and has in the unique `u`, and everything after 100. Each would write a row before it waits.
    const WAYS: [(&str, &str); 12] = [
        ("INSERT", "INSERT INTO t VALUES (1, 1, 0), (5, 9, 0)"),
        ("INSERT of a unique value", "INSERT INTO t VALUES (1, 1, 0), (6, 51, 0)"),
        ("INSERT into a gap", "INSERT INTO t VALUES (1, 1, 0), (200, 200, 0)"),
        ("INSERT ... SELECT", "INSERT INTO t SELECT id, id, 0 FROM s ORDER BY id"),
        ("INSERT IGNORE", "INSERT IGNORE INTO t VALUES (1, 1, 0), (5, 9, 0)"),
        ("ON DUPLICATE KEY UPDATE", "INSERT INTO t VALUES (2, 2, 0), (5, 9, 0) ON DUPLICATE KEY UPDATE v = 9"),
        ("REPLACE", "REPLACE INTO t VALUES (2, 2, 9), (5, 9, 9)"),
        ("UPDATE to a unique value", "UPDATE t SET v = 9, u = IF(id = 2, 22, 51) WHERE id IN (2, 3)"),
        ("LOAD DATA", "LOAD DATA LOCAL INFILE 'x' INTO TABLE t"),
        ("a child's parent", "INSERT INTO c VALUES (1, 2), (2, 5)"),
        ("a trigger", "INSERT INTO fires VALUES (1), (5)"),
        ("a procedure with a handler", "CALL p()"),
    ];
    let own = ours::Server::start().await;
    let url = std::env::var("ROLL_COMPAT_URL").unwrap_or_else(|_| own.url.clone());
    let connect = async |database: &str| {
        let mut c = Conn::new(Opts::from_url(&url).unwrap()).await.unwrap();
        c.query_drop(format!("USE {database}")).await.unwrap();
        c.query_drop("SET innodb_lock_wait_timeout = 5").await.unwrap();
        c
    };
    let one = async |n: usize, name: &str, sql: &str| -> Result<(), String> {
        let database = format!("waits_{n}");
        let mut made = Conn::new(Opts::from_url(&url).unwrap()).await.unwrap();
        for sql in ["DROP DATABASE IF EXISTS", "CREATE DATABASE"] {
            made.query_drop(format!("{sql} {database}")).await.unwrap();
        }
        let (mut has, mut waits) = (connect(&database).await, connect(&database).await);
        for sql in [
            "CREATE TABLE t (id INT PRIMARY KEY, u INT UNIQUE, v INT)", "INSERT INTO t VALUES (2, 2, 0), (3, 3, 0), (5, 50, 0), (100, 100, 0)",
            "CREATE TABLE s (id INT PRIMARY KEY)", "INSERT INTO s VALUES (1), (5)",
            "CREATE TABLE c (id INT PRIMARY KEY, t INT, FOREIGN KEY (t) REFERENCES t (id))",
            "CREATE TABLE fires (id INT PRIMARY KEY)", "CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW INSERT INTO t VALUES (NEW.id, NEW.id, 0)",
            "CREATE PROCEDURE p() BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SET @handled = 1; INSERT INTO t VALUES (1, 1, 0), (5, 9, 0); INSERT INTO t VALUES (7, 7, 0); END",
            "BEGIN", "UPDATE t SET u = 51 WHERE id = 5", "SELECT id FROM t WHERE id = 200 FOR UPDATE",
        ] {
            has.query_drop(sql).await.unwrap();
        }
        waits.query_drop("BEGIN").await.unwrap();
        waits.query_drop("INSERT INTO t VALUES (90, 90, 0)").await.unwrap();
        waits.set_infile_handler(async move { Ok(futures::stream::iter([Ok("1\t1\t0\n5\t9\t0\n".into())]).boxed()) });
        let (id, sql) = (waits.id(), sql.to_string());
        let statement = tokio::spawn(async move { (waits.query_drop(sql).await, waits) });
        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
        if statement.is_finished() {
            return Err(format!("{name} didn't wait: {:?}", statement.await.unwrap().0));
        }
        let began = std::time::Instant::now();
        has.query_drop(format!("KILL QUERY {id}")).await.unwrap();
        let (said, mut waits) = statement.await.unwrap();
        let took = began.elapsed();
        println!("{name}: {said:?} {took:.1?} after KILL");
        if !matches!(&said, Err(mysql_async::Error::Server(e)) if e.code == 1317 && e.state == "70100") || took > std::time::Duration::from_secs(1) {
            return Err(format!("{name}: {said:?} {took:.1?} after KILL"));
        }
        // What it has still sees nothing of the statement, and so does everybody once both are through.
        let there = "SELECT CONCAT_WS(' ', (SELECT GROUP_CONCAT(id, ':', u, ':', v ORDER BY id) FROM t), (SELECT COUNT(*) FROM c), (SELECT COUNT(*) FROM fires), @handled)";
        let seen = rows(&mut waits, there).await;
        waits.query_drop("COMMIT").await.unwrap();
        has.query_drop("ROLLBACK").await.unwrap();
        let left = rows(&mut has, there).await;
        has.query_drop(format!("DROP DATABASE {database}")).await.unwrap();
        let want = ["2:2:0,3:3:0,5:50:0,90:90:0,100:100:0 0 0"];
        if seen == want && left == want { Ok(()) } else { Err(format!("{name} left {seen:?}, and then {left:?}")) }
    };
    let all = futures::future::join_all(WAYS.iter().enumerate().map(|(n, (name, sql))| one(n, name, sql))).await;
    let wrong: Vec<String> = all.into_iter().filter_map(Result::err).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// `max_execution_time` ends a query that waits for a row, and nothing else: whoever writes waits as long as for any lock.
/// (With `ROLL_COMPAT_URL` as above.)
#[tokio::test(flavor = "multi_thread")]
async fn a_time_limit_is_for_queries() {
    let own = ours::Server::start().await;
    let url = std::env::var("ROLL_COMPAT_URL").unwrap_or_else(|_| own.url.clone());
    let (mut has, mut waits) = (Conn::new(Opts::from_url(&url).unwrap()).await.unwrap(), Conn::new(Opts::from_url(&url).unwrap()).await.unwrap());
    for sql in ["DROP DATABASE IF EXISTS timed", "CREATE DATABASE timed", "CREATE TABLE timed.t (id INT PRIMARY KEY, v INT)", "INSERT INTO timed.t VALUES (1, 0), (5, 0)", "BEGIN", "UPDATE timed.t SET v = 1 WHERE id = 5"] {
        has.query_drop(sql).await.unwrap();
    }
    waits.query_drop("SET innodb_lock_wait_timeout = 2, max_execution_time = 300").await.unwrap();
    for (sql, code) in [
        ("SELECT v FROM timed.t WHERE id = 5 FOR UPDATE", 3024), ("SELECT v FROM timed.t WHERE id = 5 FOR SHARE", 3024),
        ("INSERT INTO timed.t VALUES (2, 0), (5, 0)", 1205), ("INSERT INTO timed.t SELECT id + 4, 0 FROM timed.t WHERE id = 1", 1205), ("UPDATE timed.t SET v = 2 WHERE id = 5", 1205),
    ] {
        match waits.query_drop(sql).await {
            Err(mysql_async::Error::Server(e)) if e.code == code => {}
            said => panic!("{sql}: {said:?}"),
        }
    }
    has.query_drop("ROLLBACK").await.unwrap();
    assert_eq!(rows(&mut has, "SELECT id, v FROM timed.t").await, ["1|0", "5|0"]);
    has.query_drop("DROP DATABASE timed").await.unwrap();
}

/// A table that takes long to fill holds up nobody else's definitions. (With `ROLL_COMPAT_URL` as above.)
#[tokio::test(flavor = "multi_thread")]
async fn a_long_copy_holds_up_no_other_definition() {
    let own = ours::Server::start().await;
    let url = std::env::var("ROLL_COMPAT_URL").unwrap_or_else(|_| own.url.clone());
    let connect = async || Conn::new(Opts::from_url(&url).unwrap()).await.unwrap();
    let (mut has, mut fills, mut other) = (connect().await, connect().await, connect().await);
    for sql in [
        "DROP DATABASE IF EXISTS copies", "CREATE DATABASE copies", "CREATE TABLE copies.s (id INT PRIMARY KEY)", "INSERT INTO copies.s VALUES (1), (5)",
        "CREATE TABLE copies.u (id INT PRIMARY KEY, v INT)", "INSERT INTO copies.u VALUES (7, 7)", "BEGIN", "SELECT id FROM copies.s WHERE id = 5 FOR UPDATE",
    ] {
        has.query_drop(sql).await.unwrap();
    }
    let filled = tokio::spawn(async move { fills.query_drop("CREATE TABLE copies.made SELECT id FROM copies.s").await });
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    for sql in [
        "CREATE TABLE copies.one (id INT PRIMARY KEY)", "INSERT INTO copies.one VALUES (11)", "CREATE TEMPORARY TABLE copies.two (id INT PRIMARY KEY)", "INSERT INTO copies.two VALUES (12)",
        "ALTER TABLE copies.u MODIFY v BIGINT, ALGORITHM=COPY", "CREATE TABLE copies.three SELECT 13 AS id", "TRUNCATE copies.one", "INSERT INTO copies.one VALUES (14)",
    ] {
        tokio::time::timeout(std::time::Duration::from_secs(10), other.query_drop(sql)).await.unwrap_or_else(|_| panic!("it waits: {sql}")).unwrap();
    }
    assert!(!filled.is_finished(), "nothing was being filled");
    has.query_drop("COMMIT").await.unwrap();
    filled.await.unwrap().unwrap();
    // Each has its own rows.
    for (table, its) in [("made", &["1", "5"][..]), ("one", &["14"]), ("two", &["12"]), ("three", &["13"]), ("u", &["7"])] {
        assert_eq!(rows(&mut other, &format!("SELECT id FROM copies.{table} ORDER BY id")).await, its, "{table}");
    }
    has.query_drop("DROP DATABASE copies").await.unwrap();
}
