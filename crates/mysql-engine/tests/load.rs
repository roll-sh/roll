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
