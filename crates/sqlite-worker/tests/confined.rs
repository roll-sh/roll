//! What a tenant can't do from SQL, nor with a bug in SQLite that runs their code, and what happens to the others when they try.

use sqlite_worker::store::Db as Store;
use sqlite_worker::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

test_worker!(worker_main_with(probe));

/// Runs in the worker: what the tenant's code would try there. Answers what the system said.
fn probe(what: &str) -> String {
    let (what, arg) = what.split_once(' ').unwrap_or((what, ""));
    let path = std::ffi::CString::new(arg).unwrap();
    let rc = unsafe {
        match what {
            "open" => libc::open(path.as_ptr(), libc::O_RDONLY) as i64,
            "create" => libc::open(path.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o600) as i64,
            "socket" => libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) as i64,
            "unix" => libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) as i64,
            "fork" => libc::syscall(libc::SYS_clone, libc::SIGCHLD, 0, 0, 0, 0),
            "exec" => libc::execve(c"/bin/sh".as_ptr(), [std::ptr::null()].as_ptr(), [std::ptr::null()].as_ptr()) as i64,
            "kill" => libc::kill(libc::getppid(), 0) as i64,
            "ptrace" => libc::ptrace(libc::PTRACE_ATTACH, libc::getppid(), 0, 0),
            "code" => libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_EXEC, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) as i64,
            "crash" => std::ptr::read_volatile(8 as *const i64),
            "spin" => loop {
                std::hint::spin_loop()
            },
            "memory" => {
                // (Taken and used.)
                for n in 0.. {
                    let at = libc::mmap(std::ptr::null_mut(), 16 << 20, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
                    if at == libc::MAP_FAILED {
                        return (n * 16).to_string();
                    }
                    libc::memset(at, 1, 16 << 20);
                }
                0
            }
            "environment" => return std::env::vars().filter(|(k, _)| k != "TZ" && k != "ROLL_SQLITE_WORKER").map(|(k, _)| k).collect::<Vec<_>>().join(" "),
            _ => unreachable!(),
        }
    };
    if rc == -1 { std::io::Error::last_os_error().raw_os_error().map_or("failed".into(), |e| if e == libc::EPERM { "not permitted".into() } else { format!("error {e}") }) } else { format!("did it: {rc}") }
}

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 10_000, answer_bytes: 32 << 20, truncate: false };

fn pool(change: impl FnOnce(&mut Config)) -> Arc<Pool> {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    change(&mut cfg);
    Pool::new(cfg)
}

fn open(pool: &Arc<Pool>) -> Arc<Db> {
    Db::open(pool, Store::memory(Duration::ZERO)).unwrap()
}

async fn run(c: &mut Conn, sql: &str) -> Result<Answer, Error> {
    c.execute(Statement::new(sql, vec![]), BOUNDS).await
}

async fn one(c: &mut Conn, sql: &str) -> String {
    match run(c, sql).await.unwrap_or_else(|e| panic!("{sql}: {e}")).rows.remove(0).remove(0) {
        Value::Text(s) => s,
        Value::Integer(n) => n.to_string(),
        v => format!("{v:?}"),
    }
}

#[tokio::test]
async fn sql_reaches_nothing_but_its_database() {
    let db = open(&pool(|_| {}));
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(n)").await.unwrap();
    for sql in [
        "ATTACH '/etc/passwd' AS x",
        "ATTACH '' AS x",
        "ATTACH 'file:/tmp/x?vfs=unix' AS x",
        "ATTACH ('/tmp/' || 'x') AS x",
        "DETACH main",
        "VACUUM INTO '/tmp/stolen'",
        "SELECT load_extension('/lib/x86_64-linux-gnu/libc.so.6')",
        "SELECT readfile('/etc/passwd')",
        "SELECT fts3_tokenizer('simple', x'4141414141414141')",
        "PRAGMA writable_schema = ON",
        "PRAGMA temp_store_directory = '/tmp'",
        "PRAGMA hard_heap_limit = 0",
        "PRAGMA trusted_schema = OFF",
        "PRAGMA temp.busy_timeout = 100000000",
        "UPDATE sqlite_schema SET sql = 'x'",
    ] {
        assert!(matches!(run(&mut c, sql).await, Err(Error::Sql(_))), "{sql}");
    }
    // What an ORM sets on every connection is answered with what is so.
    for (sql, says) in [("PRAGMA journal_mode = DELETE", "wal"), ("PRAGMA journal_mode", "wal"), ("PRAGMA synchronous", "2"), ("PRAGMA page_size", "4096"), ("PRAGMA locking_mode = EXCLUSIVE", "normal"), ("PRAGMA busy_timeout = 100", "100")] {
        let a = run(&mut c, sql).await.unwrap();
        assert_eq!(a.columns[0].name, sql.split(' ').nth(1).unwrap());
        assert_eq!(a.rows, [[Value::Text(says.into())]], "{sql}");
    }
    run(&mut c, "PRAGMA synchronous = OFF").await.unwrap();
}

/// With code of their own running in the worker a tenant still has nothing: no file, network, process or other's memory.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_bug_in_sqlite_reaches_nothing_either() {
    let db = open(&pool(|_| {}));
    let mut c = db.connect().await.unwrap();
    for what in ["open /etc/passwd", "open /proc/self/environ", "create /tmp/roll-sqlite-escape", "socket", "unix", "fork", "exec", "kill", "ptrace", "code"] {
        assert_eq!(one(&mut c, &format!("SELECT roll_probe('{what}')")).await, "not permitted", "{what}");
    }
    assert_eq!(one(&mut c, "SELECT roll_probe('environment')").await, "");
}

/// A crash, a loop that hears nothing and memory without end cost the tenant their connections, and nobody else anything.
#[tokio::test]
async fn a_broken_worker_is_only_its_tenants_trouble() {
    let pool = pool(|_| {});
    let (db, other) = (open(&pool), open(&pool));
    let mut theirs = other.connect().await.unwrap();
    run(&mut theirs, "CREATE TABLE t(n)").await.unwrap();
    run(&mut db.connect().await.unwrap(), "CREATE TABLE kept(n)").await.unwrap();

    let mut c = db.connect().await.unwrap();
    run(&mut c, "BEGIN IMMEDIATE").await.unwrap();
    run(&mut c, "INSERT INTO kept VALUES (1)").await.unwrap();
    assert!(matches!(run(&mut c, "SELECT roll_probe('crash')").await, Err(Error::Lost(_))));
    assert!(matches!(run(&mut c, "SELECT 1").await, Err(Error::Lost(_))));
    // The next connection has a new worker, and the database as it was committed.
    let mut c = db.connect().await.unwrap();
    assert_eq!(one(&mut c, "SELECT count(*) FROM kept").await, "0");

    let start = Instant::now();
    let spin = c.execute(Statement::new("SELECT roll_probe('spin')", vec![]), Bounds { time_ms: 200, ..BOUNDS }).await;
    assert!(matches!(spin, Err(Error::Lost(_))) && start.elapsed() < Duration::from_secs(4), "{spin:?} after {:?}", start.elapsed());

    #[cfg(target_os = "linux")]
    {
        let got = one(&mut db.connect().await.unwrap(), "SELECT roll_probe('memory')").await;
        // (About 600 MB on Linux. gVisor only bounds addresses, which are more.)
        assert!(got.parse::<usize>().unwrap() < 5000, "it got {got} MB");
        println!("a worker gets at most {got} MB");
    }
    run(&mut theirs, "INSERT INTO t VALUES (1)").await.unwrap();
    assert_eq!(pool.running(), 3, "two workers and their nursery");
}

/// SQL that would take all time or all memory ends with an error, and its connection goes on.
#[tokio::test]
async fn bombs() {
    let pool = pool(|c| c.limits.heap_bytes = 48 << 20);
    let forever = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";
    for (sql, code) in [
        (forever, "SQLITE_INTERRUPT"),
        ("SELECT randomblob(2000000000)", "SQLITE_TOOBIG"),
        ("SELECT hex(zeroblob(12000000))", "SQLITE_TOOBIG"),
        ("SELECT sum(length(b)) FROM (WITH RECURSIVE s(i, b) AS (SELECT 1, randomblob(100000) UNION ALL SELECT i + 1, randomblob(100000) FROM s WHERE i < 10000) SELECT b FROM s ORDER BY b)", "SQLITE_NOMEM"),
        ("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 100000000) SELECT printf('%0100d', i) FROM s", "SQLITE_TOOBIG"),
    ] {
        let db = open(&pool);
        let mut c = db.connect().await.unwrap();
        let start = Instant::now();
        match c.execute(Statement::new(sql, vec![]), Bounds { time_ms: 1500, ..BOUNDS }).await {
            Err(Error::Sql(e)) => assert!(code_name(e.code) == code || code_name(e.code) == "SQLITE_INTERRUPT", "{sql}: {e:?}"),
            other => panic!("{sql}: {other:?}"),
        }
        assert!(start.elapsed() < Duration::from_secs(4), "{sql} took {:?}", start.elapsed());
        assert_eq!(one(&mut c, "SELECT 1").await, "1", "after {sql}");
    }
    // Deep SQL is refused, not a stack that overflows.
    let db = open(&pool);
    let mut c = db.connect().await.unwrap();
    for deep in [format!("SELECT {}1{}", "(".repeat(50_000), ")".repeat(50_000)), format!("SELECT 1{}", "+1".repeat(50_000)), format!("SELECT json('{}{}')", "[".repeat(100_000), "]".repeat(100_000))] {
        assert!(matches!(run(&mut c, &deep).await, Err(Error::Sql(_))), "{}…", &deep[..20]);
    }
    // Nobody waits for the answer any more: the statement stops, and the write lock is free.
    run(&mut c, "CREATE TABLE t(n)").await.unwrap();
    let mut gone = db.connect().await.unwrap();
    let endless = format!("INSERT INTO t {forever}");
    assert!(tokio::time::timeout(Duration::from_millis(300), run(&mut gone, &endless)).await.is_err());
    drop(gone);
    run(&mut c, "INSERT INTO t VALUES (1)").await.unwrap();
    assert_eq!(one(&mut c, "SELECT count(*) FROM t").await, "1");
}

#[tokio::test]
async fn read_only_is_refused_by_sqlite() {
    let db = open(&pool(|_| {}));
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(n)").await.unwrap();
    let only = Bounds { read_only: true, ..BOUNDS };
    for sql in ["INSERT INTO t VALUES (1)", "DROP TABLE t", "VACUUM", "PRAGMA user_version = 3", "ANALYZE", "BEGIN IMMEDIATE", "INSERT INTO t VALUES (1) RETURNING n"] {
        match c.execute(Statement::new(sql, vec![]), only).await {
            Err(Error::Sql(e)) => assert_eq!((code_name(e.code), e.message.as_str()), ("SQLITE_READONLY", "attempt to write a readonly database"), "{sql}"),
            other => panic!("{sql}: {other:?}"),
        }
    }
    assert!(c.sequence("SELECT 1; DELETE FROM t".into(), only).await.is_err());
    c.execute(Statement::new("SELECT * FROM t", vec![]), only).await.unwrap();
}

/// A commit that object storage doesn't take is an error, and the database goes on with what it had.
#[tokio::test]
async fn storage_that_fails() {
    let store = Store::memory(Duration::from_millis(20));
    let db = Db::open(&pool(|_| {}), store.clone()).unwrap();
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(n)").await.unwrap();
    assert_eq!(store.acknowledged(), 0);
    c.settle().await.unwrap();
    assert_eq!(store.acknowledged(), 1);
    store.break_storage(true);
    let e = run(&mut c, "INSERT INTO t VALUES (1)").await.unwrap_err();
    assert_eq!(e.to_string(), "object storage: it doesn't answer");
    assert!(c.state().autocommit);
    store.break_storage(false);
    assert_eq!(one(&mut c, "SELECT count(*) FROM t").await, "0");
    run(&mut c, "INSERT INTO t VALUES (2)").await.unwrap();
    assert_eq!(one(&mut c, "SELECT group_concat(n) FROM t").await, "2");
    store.break_storage(true);
    assert!(c.settle().await.is_err());
}

/// Nothing is left of a database that isn't used, nor of the pool: no process and no thread.
#[tokio::test]
async fn an_idle_node_has_no_worker() {
    let pool = pool(|c| c.warm = Duration::from_millis(400));
    let db = open(&pool);
    let c = db.connect().await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(100), db.idle(Duration::ZERO)).await.is_err());
    assert!(!db.try_close());
    drop(c);
    db.idle(Duration::from_millis(50)).await;
    assert!(db.try_close());
    assert!(matches!(db.connect().await, Err(Error::Closed)));
    let until = Instant::now() + Duration::from_secs(5);
    while pool.running() > 0 {
        assert!(Instant::now() < until, "{} are left", pool.running());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_import_replaces_the_pages() {
    let file = {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE t(n); INSERT INTO t VALUES (5), (6);").unwrap();
        c.serialize("main").unwrap().to_vec()
    };
    let db = open(&pool(|_| {}));
    assert_eq!(one(&mut db.connect().await.unwrap(), "SELECT 1").await, "1");
    let mut to = db.rewrite().await.unwrap();
    assert_eq!(to.version(), 0);
    to.put(file.chunks(PAGE).enumerate().map(|(i, p)| (i as u32 + 1, p.to_vec().into())).collect()).await.unwrap();
    to.finish((file.len() / PAGE) as u32).await.unwrap();
    assert_eq!(one(&mut db.connect().await.unwrap(), "SELECT sum(n) FROM t").await, "11");
}

/// Not a bound, a measurement: `--nocapture` prints it.
#[tokio::test]
async fn how_long_a_start_takes() {
    let pool = pool(|c| c.warm = Duration::from_secs(5));
    for round in ["first", "next", "next"] {
        let db = open(&pool);
        let start = Instant::now();
        let mut c = db.connect().await.unwrap();
        let connected = start.elapsed();
        one(&mut c, "SELECT 1").await;
        let first = start.elapsed();
        let start = Instant::now();
        for _ in 0..200 {
            one(&mut c, "SELECT 1").await;
        }
        println!("{round}: connected after {connected:?}, answered after {first:?}, then {:?} a statement", start.elapsed() / 200);
    }
}
