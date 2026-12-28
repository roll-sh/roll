//! rv-worker on working time (7eeca157d6): says what should hold, and fails where it doesn't.
#![cfg(target_os = "linux")]

mod common;

use sqlite_worker::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

test_worker!(worker_main_with(probe));

/// Code of a tenant's in the worker: it ends its request by itself, at no cost, and works on for two seconds.
fn probe(what: &str) -> String {
    if what == "works on" {
        // (`End`: an error without words, autocommit, and zeros.)
        let message = [6u8, 1, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut frame = [(message.len() as u32).to_le_bytes(), [0; 4]].concat();
        frame.extend(message);
        unsafe { libc::write(0, frame.as_ptr() as *const _, frame.len()) };
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(2) {
            std::hint::spin_loop();
        }
    }
    String::new()
}

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 20_000, answer_bytes: 32 << 20, truncate: false };
const ENDLESS: &str = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A database, and the working time it's billed, in microseconds.
async fn open() -> (Arc<Db>, Arc<AtomicU64>) {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    let billed = Arc::new(AtomicU64::new(0));
    let sum = billed.clone();
    (Db::open(&Pool::new(cfg), common::database().await, move |u| _ = sum.fetch_add(u.work_us, Relaxed)).unwrap(), billed)
}

async fn run(c: &mut Conn, sql: &str) -> Result<Answer, Error> {
    c.execute(Statement::new(sql, vec![]), BOUNDS).await
}

/// A. A database that is closed under its statements (deleted, restored, moved) pays for what they had worked.
#[tokio::test(flavor = "multi_thread")]
async fn a_close_does_not_forgive_what_was_worked() {
    let _turn = TURN.lock().await;
    let (db, billed) = open().await;
    let mut conns = vec![];
    for _ in 0..2 {
        let mut c = db.connect().await.unwrap();
        run(&mut c, "SELECT 1").await.unwrap();
        conns.push(c);
    }
    let before = billed.load(Relaxed);
    let running: Vec<_> = conns.into_iter().map(|mut c| tokio::spawn(async move { run(&mut c, ENDLESS).await.map(|_| ()) })).collect();
    tokio::time::sleep(Duration::from_secs(2)).await;
    db.close();
    for r in running {
        println!("close: a statement hears {:?}", r.await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ms = (billed.load(Relaxed) - before) / 1000;
    println!("close: two statements worked for 2 s, billed {ms} ms");
    assert!(ms >= 1000, "{ms} ms");
}

/// B. A tenant's code that ends its request and works on pays for that too, also if nobody asks for anything after it.
#[tokio::test(flavor = "multi_thread")]
async fn work_after_the_last_answer_is_billed() {
    let _turn = TURN.lock().await;
    let (db, billed) = open().await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "SELECT 1").await.unwrap();
    let before = billed.load(Relaxed);
    let r = run(&mut c, "SELECT roll_probe('works on')").await.map(|_| ());
    println!("after: its request ends as {r:?}");
    drop(c);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(db.try_close(), "nobody uses it");
    let ms = (billed.load(Relaxed) - before) / 1000;
    println!("after: it worked on for 2 s, billed {ms} ms");
    assert!(ms >= 1000, "{ms} ms");
}

/// C. A client that leaves while its worker starts doesn't pay for the start.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_is_never_billed() {
    let _turn = TURN.lock().await;
    let (mut whole, mut left) = (vec![], vec![]);
    for wait in 0..16 {
        let (db, billed) = open().await;
        let mut c = db.connect().await.unwrap();
        run(&mut c, "SELECT 1").await.unwrap();
        whole.push(billed.load(Relaxed));
        drop(c);
        let (db, billed) = open().await;
        let mut c = db.connect().await.unwrap();
        let _ = tokio::time::timeout(Duration::from_micros(wait * 500), run(&mut c, "SELECT 1")).await;
        drop(c);
        tokio::time::sleep(Duration::from_millis(150)).await;
        left.push(billed.load(Relaxed));
    }
    println!("start: us of a first SELECT 1: {whole:?}\nstart: us of one whose client left early: {left:?}");
    let (whole, left) = (whole.into_iter().max().unwrap(), left.into_iter().max().unwrap());
    assert!(left <= whole * 2, "{left} us, against {whole}");
}

/// D. How long rolld doesn't notice that a nursery is gone, while its workers' numbers are free for others. (It only tells.)
#[tokio::test(flavor = "multi_thread")]
async fn a_dead_nursery_is_noticed_late() {
    let _turn = TURN.lock().await;
    let (db, billed) = open().await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "SELECT 1").await.unwrap();
    let parent = |pid: u32| std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| s.rsplit(')').next()?.split_whitespace().nth(1)?.parse::<u32>().ok());
    let children = |of: u32| std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()).filter(|p| parent(*p) == Some(of)).collect::<Vec<_>>();
    let [nursery] = children(std::process::id())[..] else { panic!("one nursery") };
    let workers = children(nursery);
    let before = billed.load(Relaxed);
    // (This test's own child, by its number.)
    unsafe { libc::kill(nursery as i32, libc::SIGKILL) };
    tokio::time::sleep(Duration::from_secs(3)).await;
    let there: Vec<bool> = workers.iter().map(|p| std::path::Path::new(&format!("/proc/{p}")).exists()).collect();
    println!("nursery: 3 s after its end its workers' numbers are still taken: {there:?}, and the connection is kept");
    let r = run(&mut c, "SELECT 1").await.map(|_| ());
    println!("nursery: then a request hears {r:?}, billed {} us", billed.load(Relaxed) - before);
}
