//! rv-worker's fourth look: do the workers end with rolld, however it ends? (rolld is this test binary, started once more.)

mod common;

use sqlite_worker::*;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

test_worker!();

const ROLE: &str = "RV_ROLLD";

/// Plays rolld when it's told to: it has two databases in use, says so, and does as told.
#[tokio::test(flavor = "multi_thread")]
async fn plays_rolld() {
    let Ok(how) = std::env::var(ROLE) else { return };
    let mut cfg = Config::new(Program::test());
    cfg.limits.connections = 3;
    let pool = Pool::new(cfg);
    let mut all = vec![];
    for _ in 0..2 {
        let db = Db::open(&pool, common::database().await, |_| {}).unwrap();
        let mut c = db.connect().await.unwrap();
        c.execute(Statement::new("SELECT 1", vec![]), Bounds { read_only: true, time_ms: 5000, answer_bytes: 1 << 20, truncate: false }).await.unwrap();
        all.push((db, c));
    }
    if how == "busy" {
        // One of them is in the middle of a function that hears nothing.
        let (_, mut c) = all.pop().unwrap();
        tokio::spawn(async move {
            let like = "SELECT replace(hex(zeroblob(4000000)), '0', 'a') LIKE '%' || replace(hex(zeroblob(20000)), '0', 'a') || 'b'";
            let _ = c.execute(Statement::new(like, vec![]), Bounds { read_only: true, time_ms: 60_000, answer_bytes: 1 << 20, truncate: false }).await;
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    eprintln!("RV up");
    // (Whoever looks for its processes has a moment for that.)
    tokio::time::sleep(Duration::from_millis(400)).await;
    if how == "exits" {
        std::process::exit(0);
    }
    if how == "aborts" {
        std::process::abort();
    }
    tokio::time::sleep(Duration::from_secs(60)).await;
}

/// The value of a line of /proc/<pid>/status.
fn status(pid: u32, what: &str) -> Option<String> {
    let all = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    all.lines().find_map(|l| Some(l.strip_prefix(what)?.strip_prefix(':')?.trim().to_string()))
}

fn children(parent: u32) -> Vec<u32> {
    let all = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok());
    all.filter(|pid| status(*pid, "PPid") == Some(parent.to_string())).collect()
}

fn there(pid: u32) -> bool {
    status(pid, "State").is_some_and(|s| !s.starts_with('Z'))
}

#[cfg(target_os = "linux")]
#[test]
fn workers_end_with_rolld() {
    if std::env::var(ROLE).is_ok() || is_worker() {
        return;
    }
    let me = std::env::current_exe().unwrap();
    for (how, signals) in [("exits", &[][..]), ("aborts", &[]), ("killed", &[libc::SIGKILL]), ("terminated", &[libc::SIGTERM]), ("busy", &[libc::SIGKILL])] {
        let mut rolld = Command::new(&me).args(["--exact", "plays_rolld", "--nocapture", "--test-threads=1"]).env(ROLE, how).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        // (Their numbers are taken while it's still there.)
        let pid = rolld.id();
        let (found, looked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut all = vec![];
            while there(pid) {
                let nursery = children(pid);
                let now: Vec<u32> = nursery.iter().copied().chain(nursery.iter().flat_map(|n| children(*n))).collect();
                if now.len() > all.len() {
                    all = now;
                }
                if all.len() == 3 {
                    let _ = found.send(all.clone());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = found.send(all);
        });
        let mut lines = BufReader::new(rolld.stderr.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap().contains("RV up")), "{how}");
        let workers = looked.recv_timeout(Duration::from_secs(10)).unwrap();
        if how == "terminated" {
            // A service's SIGTERM goes to all of them: only rolld heeds it.
            for w in &workers {
                unsafe { libc::kill(*w as i32, libc::SIGTERM) };
            }
            std::thread::sleep(Duration::from_millis(500));
            assert!(workers.iter().all(|w| there(*w)), "they wait for rolld");
        }
        for s in signals {
            unsafe { libc::kill(pid as i32, *s) };
        }
        rolld.wait().unwrap();
        let start = Instant::now();
        // (Gone for a while: one that is just ending can look gone and there by turns.)
        let mut gone = 0;
        while gone < 50 && start.elapsed() < Duration::from_secs(5) {
            gone = if workers.iter().any(|w| there(*w)) { 0 } else { gone + 1 };
            std::thread::sleep(Duration::from_millis(2));
        }
        let left: Vec<_> = workers.iter().filter(|w| there(**w)).collect();
        println!("end: rolld {how}: {} processes, all gone for 100 ms after {:?}, left: {left:?}", workers.len(), start.elapsed());
        assert!(workers.len() == 3 && left.is_empty(), "{how}: {workers:?}, {left:?}");
    }
}
