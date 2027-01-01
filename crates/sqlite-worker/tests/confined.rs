//! What a tenant can't do from SQL, nor with a bug in SQLite that runs their code, and what happens to the others when they try.

mod common;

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
            "shared" => libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_ANONYMOUS, -1, 0) as i64,
            "crash" => std::ptr::read_volatile(std::ptr::without_provenance::<i64>(16)),
            // (Its SIGABRT is refused, and so is a new handler for it.)
            "abort" => libc::abort(),
            "allocation" => std::hint::black_box(Vec::<u8>::with_capacity(1 << 40)).len() as i64,
            "spin" => loop {
                std::hint::spin_loop()
            },
            "memory" => {
                for n in 0.. {
                    let at = libc::mmap(std::ptr::null_mut(), 16 << 20, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
                    if at == libc::MAP_FAILED {
                        return (n * 16).to_string();
                    }
                }
                0
            }
            "environment" => return std::env::vars().filter(|(k, _)| !["TZ", "ROLL_SQLITE_WORKER", "MIMALLOC_ARENA_EAGER_COMMIT", "MIMALLOC_PURGE_DELAY"].contains(&k.as_str())).map(|(k, _)| k).collect::<Vec<_>>().join(" "),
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

async fn open(pool: &Arc<Pool>) -> Arc<Db> {
    Db::open(pool, common::database().await, |_| {}).unwrap()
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
    let db = open(&pool(|_| {})).await;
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
    let db = open(&pool(|_| {})).await;
    let mut c = db.connect().await.unwrap();
    for what in ["open /etc/passwd", "open /proc/self/environ", "create /tmp/roll-sqlite-escape", "socket", "unix", "fork", "exec", "kill", "ptrace", "code", "shared"] {
        assert_eq!(one(&mut c, &format!("SELECT roll_probe('{what}')")).await, "not permitted", "{what}");
    }
    assert_eq!(one(&mut c, "SELECT roll_probe('environment')").await, "");
}

/// A crash, a loop that hears nothing and memory without end cost the tenant their connections, and nobody else anything.
#[tokio::test]
async fn a_broken_worker_is_only_its_tenants_trouble() {
    let pool = pool(|_| {});
    let (db, other) = (open(&pool).await, open(&pool).await);
    let mut theirs = other.connect().await.unwrap();
    run(&mut theirs, "CREATE TABLE t(n)").await.unwrap();
    run(&mut db.connect().await.unwrap(), "CREATE TABLE kept(n)").await.unwrap();

    let mut c = db.connect().await.unwrap();
    run(&mut c, "BEGIN IMMEDIATE").await.unwrap();
    run(&mut c, "INSERT INTO kept VALUES (1)").await.unwrap();
    let start = Instant::now();
    assert!(matches!(run(&mut c, "SELECT roll_probe('crash')").await, Err(Error::Lost(_))));
    assert!(start.elapsed() < Duration::from_secs(5), "it was noticed after {:?}", start.elapsed());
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
        // (About 500 MB on Linux. gVisor only bounds addresses, which are more.) Too little is as wrong: a statement within
        // SQLite's own limits would end the process, and all its connections with it.
        assert!((300..5000).contains(&got.parse::<usize>().unwrap()), "it got {got} MB");
        println!("a worker gets at most {got} MB");
    }
    run(&mut theirs, "INSERT INTO t VALUES (1)").await.unwrap();
    assert_eq!(pool.running(), 3, "two workers and their nursery");
}

/// A worker that gives itself up is gone at once, though it can neither send itself a signal nor say what one does: `abort()`, and
/// an allocation that fails, which ends in it.
#[tokio::test]
async fn a_worker_can_end_itself() {
    let db = open(&pool(|_| {})).await;
    for how in ["abort", "allocation"] {
        let mut c = db.connect().await.unwrap();
        let start = Instant::now();
        let r = run(&mut c, &format!("SELECT roll_probe('{how}')")).await;
        println!("{how}: {:?} after {:?}", r.as_ref().map(|_| ()), start.elapsed());
        assert!(matches!(r, Err(Error::Lost(_))) && start.elapsed() < Duration::from_secs(5), "{how}: after {:?}", start.elapsed());
    }
    assert_eq!(one(&mut db.connect().await.unwrap(), "SELECT 1").await, "1");
}

/// It is what the kernel ends when the node runs out of memory; and it has all its threads from its start, which is why a node has
/// no more workers than its limit of tasks allows.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_worker_as_the_kernel_sees_it() {
    // The value of a line of /proc/<pid>/status.
    let status = |pid: u32, what: &str| {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        status.lines().find_map(|l| l.strip_prefix(what)?.strip_prefix(':')?.trim().parse::<u32>().ok())
    };
    let children = |parent: u32| -> Vec<u32> {
        let all = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok());
        all.filter(|pid| status(*pid, "PPid") == Some(parent)).collect()
    };
    let pool = pool(|c| c.limits.connections = 9);
    let db = open(&pool).await;
    let mut c = db.connect().await.unwrap();
    // (A connection is there before its worker is. Once that has answered, all of its threads must be, for its filter is set after them.)
    run(&mut c, "SELECT 1").await.unwrap();
    // (Other tests have theirs. This one's has another number of threads: 9 connections, 4 more, and the one for orders.)
    let workers: Vec<u32> = children(std::process::id()).into_iter().flat_map(children).filter(|pid| status(*pid, "Threads") == Some(14)).collect();
    println!("workers with 14 threads: {workers:?}, and at most {} at a time", pool.most_workers());
    assert_eq!(workers.len(), 1);
    // Each of them is held by the filter. (Where the system says so.)
    for thread in std::fs::read_dir(format!("/proc/{}/task", workers[0])).unwrap().flatten() {
        let said = std::fs::read_to_string(thread.path().join("status")).unwrap_or_default();
        for (what, is) in [("NoNewPrivs:", "1"), ("Seccomp:", "2")] {
            let has = said.lines().find_map(|l| l.strip_prefix(what)).map(str::trim);
            assert!(has.is_none_or(|h| h == is), "{:?}: {what} {has:?}", thread.file_name());
        }
    }
    // (Not every sandbox has it.)
    if std::path::Path::new("/proc/self/oom_score_adj").exists() {
        assert_eq!(std::fs::read_to_string(format!("/proc/{}/oom_score_adj", workers[0])).unwrap().trim(), "1000");
    }
    if std::path::Path::new("/proc/sys/kernel/threads-max").exists() {
        let many = Pool::new({
            let mut cfg = Config::new(Program::test());
            cfg.limits.connections = 1 << 24;
            cfg
        });
        assert!(many.most_workers() < 512, "{}", many.most_workers());
    }
}

/// Where a worker can't have what it needs, that is said before anybody's statement runs, and what it is.
#[tokio::test]
async fn a_node_where_workers_cannot_run_says_why() {
    let me = std::env::current_exe().unwrap();
    for (what, args, says) in [
        // (Addresses for the program, and not for all of its threads.)
        ("few addresses", vec!["-c".into(), format!("ulimit -v 500000; exec {} --exact sqlite_worker_process --nocapture --test-threads=1", me.display())], "threads can't be made"),
        ("another program", vec!["-c".into(), "exit 3".into()], "exit status: 3"),
    ] {
        let pool = pool(|c| c.program = Program { path: "/bin/sh".into(), args: args.into_iter().map(std::ffi::OsString::from).collect() });
        let e = open(&pool).await.connect().await.map(|_| ()).unwrap_err();
        // (For whoever runs the node, not for its clients.)
        let Error::Start(why) = &e else { panic!("{what}: {e}") };
        println!("{what}: {e}: {why}");
        assert!(why.to_string().contains(says) && !e.to_string().contains(says), "{what}: {why}");
    }
}

/// It has the memory that `Limits` promise. (Linux counts its threads' stacks in it, which gVisor doesn't.)
#[tokio::test]
async fn a_worker_has_the_memory_it_is_promised() {
    let db = open(&pool(|_| {})).await;
    let mut c = db.connect().await.unwrap();
    let sort = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60) SELECT sum(length(b)) FROM (SELECT randomblob(1000000) AS b FROM s ORDER BY b)";
    assert_eq!(one(&mut c, sort).await, "60000000");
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
        let db = open(&pool).await;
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
    let db = open(&pool).await;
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
    let db = open(&pool(|_| {})).await;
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

/// A client that leaves while its commit is stored: the commit goes on to its end, and the database goes on from it.
#[tokio::test]
async fn a_client_that_leaves_during_its_commit() {
    let bucket = common::new_bucket(Duration::ZERO);
    // (A transaction this small has layers of its own, which its commit writes first.)
    let log = tenant_log::Log::start("test", bucket.objects(), common::bucket::quick()).await.unwrap();
    let store = sqlite_store::Store::start(log, sqlite_store::StoreConfig { spill_bytes: 16 << 10, ..Default::default() }).unwrap();
    let written = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let sum = written.clone();
    let db = Db::open(&pool(|_| {}), common::create(&store, "sqlite/a").await, move |u| _ = sum.fetch_add(u.rows_written, std::sync::atomic::Ordering::Relaxed)).unwrap();
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(b)").await.unwrap();
    let mut leaves = db.connect().await.unwrap();
    bucket.hold(Some("/o/"));
    assert!(tokio::time::timeout(Duration::from_secs(2), run(&mut leaves, "INSERT INTO t VALUES (randomblob(400000))")).await.is_err());
    // (Nobody may say that nothing was done.)
    assert!(leaves.committed().is_some());
    drop(leaves);
    bucket.hold(None);
    run(&mut c, "INSERT INTO t VALUES (0)").await.unwrap();
    assert_eq!(one(&mut c, "SELECT count(*) FROM t").await, "2");
    assert_eq!(one(&mut c, "PRAGMA integrity_check").await, "ok");
    // (Who leaves then doesn't write for nothing.)
    assert_eq!(written.load(std::sync::atomic::Ordering::Relaxed), 2);
}

/// What object storage hasn't taken is never said to be stored, and is gone when the node is.
#[tokio::test]
async fn storage_that_fails() {
    let bucket = common::new_bucket(Duration::from_millis(20));
    let first = bucket.another();
    let store = common::create(&common::node(&first).await, "sqlite/a").await;
    let pool = pool(|c| c.settle = Duration::from_millis(400));
    let db = Db::open(&pool, store, |_| {}).unwrap();
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(n)").await.unwrap();
    assert_eq!(db.store().snapshot().unwrap().version(), 0);
    c.settle().await.unwrap();
    assert_eq!(db.store().snapshot().unwrap().version(), 1);
    bucket.faults.lock().refused = 1.0;
    run(&mut c, "INSERT INTO t VALUES (1)").await.unwrap();
    assert_eq!(one(&mut c, "SELECT count(*) FROM t").await, "1");
    assert!(matches!(c.settle().await, Err(Error::Unsure)));
    // The node is gone. Another finds what was acknowledged.
    first.die();
    drop((c, db));
    bucket.faults.lock().refused = 0.0;
    let db = Db::open(&pool, common::node(&bucket).await.open("sqlite/a").await.unwrap(), |_| {}).unwrap();
    let mut c = db.connect().await.unwrap();
    let kept = one(&mut c, "SELECT count(*) FROM t").await;
    assert_eq!(one(&mut c, "PRAGMA integrity_check").await, "ok");
    // (Unless the first node's last try went through just before: it had acknowledged neither.)
    assert!(kept == "0" || kept == "1", "{kept}");
    run(&mut c, "INSERT INTO t VALUES (2)").await.unwrap();
    c.settle().await.unwrap();
}

/// A commit that the log had when another node took the database over may be there: nobody is told to try again. One that comes
/// after that is refused, and wasn't made.
#[tokio::test]
async fn a_commit_when_another_node_takes_over() {
    let bucket = common::new_bucket(Duration::ZERO);
    let ours = bucket.another();
    let db = Db::open(&pool(|_| {}), common::create(&common::node(&ours).await, "sqlite/a").await, |_| {}).unwrap();
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(n)").await.unwrap();
    c.settle().await.unwrap();
    // Its writes don't arrive until the other node has written.
    ours.hold(Some(""));
    run(&mut c, "INSERT INTO t VALUES (1)").await.unwrap();
    let other = async {
        let node = common::node(&bucket).await;
        let theirs = Db::open(&pool(|_| {}), node.open("sqlite/a").await.unwrap(), |_| {}).unwrap();
        let mut c = theirs.connect().await.unwrap();
        run(&mut c, "CREATE TABLE theirs(n)").await.unwrap();
        c.settle().await.unwrap();
        ours.hold(None);
    };
    let (told, ()) = tokio::join!(c.settle(), other);
    println!("taken over: {told:?}");
    assert!(matches!(told, Err(Error::Unsure)), "{told:?}");
    let after = run(&mut c, "INSERT INTO t VALUES (2)").await;
    println!("after it: {after:?}");
    assert!(after.is_err());
}

/// Nothing is left of a database that isn't used, nor of the pool: no process and no thread.
#[tokio::test]
async fn an_idle_node_has_no_worker() {
    let pool = pool(|c| c.warm = Duration::from_millis(400));
    let db = open(&pool).await;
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
    let db = open(&pool(|_| {})).await;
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
        let db = open(&pool).await;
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

/// The same for a database that sleeps in object storage, 30 ms a request: open, first point read, and a scan.
#[tokio::test]
async fn how_long_a_wake_up_takes() {
    let bucket = common::new_bucket(Duration::ZERO);
    let pool = pool(|c| c.warm = Duration::from_secs(5));
    let node = common::node(&bucket).await;
    let db = Db::open(&pool, common::create(&node, "sqlite/a").await, |_| {}).unwrap();
    let mut c = db.connect().await.unwrap();
    c.sequence(
        "CREATE TABLE t(id INTEGER PRIMARY KEY, name TEXT, v TEXT); CREATE INDEX by_name ON t(name);
         WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60000) INSERT INTO t SELECT i, 'name ' || i, hex(randomblob(60)) FROM s;"
            .into(),
        BOUNDS,
    )
    .await
    .unwrap();
    c.settle().await.unwrap();
    drop(c);
    assert!(db.try_close());
    db.store().close().await.unwrap();
    bucket.faults.lock().latency = Duration::from_millis(30);
    for round in ["never woken", "woken before"] {
        let node = common::node(&bucket).await;
        let start = Instant::now();
        let db = Db::open(&pool, node.open("sqlite/a").await.unwrap(), |_| {}).unwrap();
        let opened = start.elapsed();
        let mut c = db.connect().await.unwrap();
        assert_eq!(one(&mut c, "SELECT id FROM t WHERE name = 'name 41234'").await, "41234");
        let (first, before) = (start.elapsed(), node.log().stats());
        run(&mut c, "SELECT count(*) FROM t WHERE v LIKE 'A%B'").await.unwrap();
        let (took, after) = (start.elapsed() - first, node.log().stats());
        println!("{round}: opened after {opened:?}, point read after {first:?} with {} GETs of {} KB in all", before.gets, before.bytes_got >> 10);
        let again = Instant::now();
        run(&mut c, "SELECT count(*) FROM t WHERE v LIKE 'A%B'").await.unwrap();
        println!("    a scan of 11 MB took {took:?} with {} GETs of {} KB, and from memory {:?}", after.gets - before.gets, (after.bytes_got - before.bytes_got) >> 10, again.elapsed());
        drop(c);
        assert!(db.try_close());
        db.store().close().await.unwrap();
    }
}
