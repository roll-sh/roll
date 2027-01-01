//! An engine started as roll's servers start one: a process among others on a node with much more memory than its compute's size,
//! watched by its own pages (`crates/pg-control/src/engine.rs` ends it once they are over the size) and told the size in
//! `ROLL_ENGINE_MEMORY_MB`. More table layouts than fit in it are used in turn: it stays below, where an engine that isn't told goes past.
#![cfg(target_os = "linux")]

mod common;

use common::Event;
use common::pgclient::PgClient;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

const SIZE_MB: usize = 192;
const TABLES: usize = 20;
const ROWS: usize = 90_000;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Server {
    fn start(dir: &std::path::Path, size: Option<usize>) -> (Server, u16) {
        let addr = dir.join("addr");
        let _ = std::fs::remove_file(&addr);
        let mut c = Command::new(env!("CARGO_BIN_EXE_roll-engine"));
        c.env_clear().args(["--listen", "127.0.0.1:0", "--no-sync", "--memory-budget-mb", &(SIZE_MB / 8).to_string()]);
        c.arg("--addr-file").arg(&addr).arg("--data").arg(dir.join("data")).stdout(Stdio::null()).stderr(Stdio::null());
        if let Some(mb) = size {
            c.env("ROLL_ENGINE_MEMORY_MB", mb.to_string());
        }
        let s = Server(c.spawn().unwrap());
        let began = Instant::now();
        loop {
            if let Ok(a) = std::fs::read_to_string(&addr) {
                return (s, a.parse::<std::net::SocketAddr>().unwrap().port());
            }
            assert!(began.elapsed() < Duration::from_secs(60), "the engine doesn't start");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// As roll's servers end one, and it goes by itself.
    fn stop(mut self) {
        // SAFETY: signals our own child, which hasn't been waited for.
        unsafe { libc::kill(self.0.id() as i32, libc::SIGINT) };
        assert!(self.0.wait().unwrap().success());
    }
}

fn connect(port: u16) -> PgClient {
    PgClient::connect(&format!("127.0.0.1:{port}"), "postgres", "", "postgres").unwrap()
}

fn ask(c: &mut PgClient, sql: &str) -> String {
    let events = c.simple_query(sql).unwrap();
    assert!(!events.iter().any(|e| matches!(e, Event::Error(_))), "{sql}: {events:?}");
    format!("{events:?}")
}

/// What roll's servers look at: resident pages but those of files, in MB.
fn own_mb(pid: u32) -> usize {
    let s = std::fs::read_to_string(format!("/proc/{pid}/statm")).unwrap_or_default();
    let n: Vec<usize> = s.split_whitespace().filter_map(|n| n.parse().ok()).collect();
    // SAFETY: only reads a constant of the system.
    n.get(1).map_or(0, |r| (r - n[2]) * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize >> 20)
}

/// Every table used in turn, twice, by two sessions: the most memory the engine had meanwhile, and what the tables answer.
fn used(dir: &std::path::Path, size: Option<usize>) -> (usize, Vec<String>) {
    let (s, port) = Server::start(dir, size);
    let (pid, most, done) = (s.0.id(), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
    let watch = std::thread::spawn({
        let (most, done) = (most.clone(), done.clone());
        move || {
            while !done.load(Relaxed) {
                most.fetch_max(own_mb(pid), Relaxed);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    });
    let work = |k: usize| {
        let mut c = connect(port);
        for n in 0..2 * TABLES {
            let t = (n * (2 * k + 1) + k) % TABLES;
            for i in 0..40 {
                ask(&mut c, &format!("UPDATE t{t} SET b = b + 0 WHERE id = {}", (i * 1481 + k * 700) % ROWS + 1));
                ask(&mut c, &format!("SELECT count(*), max(a) FROM t{t} WHERE b = {}", i * 7));
            }
        }
    };
    std::thread::scope(|x| {
        x.spawn(|| work(0));
        x.spawn(|| work(1));
    });
    let mut c = connect(port);
    let answers = (0..TABLES).map(|t| ask(&mut c, &format!("SELECT count(*), sum(b), min(a), max(a) FROM t{t}"))).collect();
    drop(c);
    done.store(true, Relaxed);
    watch.join().unwrap();
    s.stop();
    (most.load(Relaxed), answers)
}

/// gVisor counts a file's pages as the process's own: nothing can be told from them there.
fn cant_tell() -> bool {
    std::fs::read_to_string("/proc/self/statm").is_ok_and(|s| s.split_whitespace().nth(2) == Some("0"))
}

/// Statements that hold more than there is fail by themselves: the server lives, others go on meanwhile, and nothing of them stays.
#[test]
fn a_statement_too_large_fails_alone() {
    if cant_tell() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (s, port) = Server::start(dir.path(), Some(SIZE_MB));
    let mut c = connect(port);
    ask(&mut c, "CREATE TABLE u (id int PRIMARY KEY, t text UNIQUE); CREATE TABLE other (n int PRIMARY KEY, b int); INSERT INTO other SELECT i, 0 FROM generate_series(1, 100) i");
    let done = AtomicBool::new(false);
    let most = std::thread::scope(|x| {
        let other = x.spawn(|| {
            let (mut c, mut most, mut n) = (connect(port), 0, 0);
            while !done.load(Relaxed) {
                ask(&mut c, &format!("UPDATE other SET b = b + 1 WHERE n = {}", n % 100 + 1));
                n += 1;
                most = most.max(own_mb(s.0.id()));
            }
            assert!(ask(&mut c, "SELECT sum(b) FROM other").contains(&n.to_string()));
            most
        });
        for q in [
            "SELECT array_length(array_agg(i), 1) FROM generate_series(1, 30000000) i",
            "INSERT INTO u SELECT i, 'row number ' || i || ' of many' FROM generate_series(1, 20000000) i",
            "INSERT INTO u SELECT i, i::text FROM generate_series(1, 20000000) i ON CONFLICT (id) DO UPDATE SET t = excluded.t",
        ] {
            let events = c.simple_query(q).unwrap();
            assert!(events.iter().any(|e| matches!(e, Event::Error(e) if format!("{e:?}").contains("53200"))), "{q}: {events:?}");
            assert!(ask(&mut c, "SELECT count(*) FROM u").contains('0'));
        }
        // Within a transaction: back to its savepoint, and on.
        ask(&mut c, "BEGIN");
        ask(&mut c, "INSERT INTO other VALUES (1001, 0)");
        ask(&mut c, "SAVEPOINT s");
        let events = c.simple_query("INSERT INTO u SELECT i, 'row number ' || i || ' of many' FROM generate_series(1, 20000000) i").unwrap();
        assert!(events.iter().any(|e| matches!(e, Event::Error(e) if format!("{e:?}").contains("53200"))), "{events:?}");
        ask(&mut c, "ROLLBACK TO s");
        ask(&mut c, "INSERT INTO u SELECT i, i::text FROM generate_series(1, 1000) i");
        ask(&mut c, "COMMIT");
        assert!(ask(&mut c, "SELECT count(*) FROM u").contains("1000"));
        assert!(ask(&mut c, "SELECT count(*) FROM other WHERE n = 1001").contains('1'));
        done.store(true, Relaxed);
        other.join().unwrap()
    });
    assert!(most < SIZE_MB * 11 / 10, "{most} MB of {SIZE_MB}");
    drop(c);
    s.stop();
}

#[test]
fn a_compute_stays_below_the_size_it_is_told() {
    if cant_tell() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (s, port) = Server::start(dir.path(), None);
    std::thread::scope(|x| {
        for k in 0..2 {
            x.spawn(move || {
                let mut c = connect(port);
                for t in (k..TABLES).step_by(2) {
                    ask(&mut c, &format!("CREATE TABLE t{t} (id int PRIMARY KEY, a text, b int) WITH (autovacuum_enabled = off)"));
                    ask(&mut c, &format!("INSERT INTO t{t} SELECT i, md5((i * {TABLES} + {t})::text) || ' text of row ' || i, i % 1000 FROM generate_series(1, {ROWS}) i"));
                    ask(&mut c, &format!("CREATE INDEX ON t{t} (a)"));
                    ask(&mut c, &format!("CREATE INDEX ON t{t} (b)"));
                }
            });
        }
    });
    s.stop();
    let (told, answers) = used(dir.path(), Some(SIZE_MB));
    let (untold, same) = used(dir.path(), None);
    assert_eq!(answers, same);
    eprintln!("told its {SIZE_MB} MB: {told} MB, not told: {untold} MB");
    // (Close to it on a busy machine, where who lets the layouts go comes late.)
    assert!(told < SIZE_MB * 11 / 10, "{told} MB of {SIZE_MB}");
    assert!(untold > SIZE_MB, "the layouts would fit: {untold} MB of {SIZE_MB}");
}
