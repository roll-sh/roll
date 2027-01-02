//! Scripts of several databases on one core: how many threads they take, whose turn it is, and who can end them.

use redis_engine::{Config, Reply};
use redis_server::client::RespClient;
use redis_server::{Database, start_single};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One test at a time: all of them have one core.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn start(id: &str, busy_after: u64) -> (Arc<Database>, String) {
    // SAFETY: before any core started, and every test here sets the same.
    unsafe { std::env::set_var("ROLL_CORES", "1") };
    let db = Database::new(id, Config { busy_reply_threshold: busy_after, ..Default::default() }, 1);
    db.start_cron();
    let addr = start_single(db.clone(), None).await.unwrap().to_string();
    (db, addr)
}

async fn client(addr: &str) -> RespClient {
    let mut c = RespClient::connect(addr).await.unwrap();
    assert_eq!(c.cmd(["PING"]).await.unwrap(), Reply::status("PONG"));
    c
}

/// To a database whose script may be busy.
async fn to_busy(addr: &str) -> RespClient {
    RespClient::connect(addr).await.unwrap()
}

async fn within<F: Future>(ms: u64, what: &str, f: F) -> F::Output {
    tokio::time::timeout(Duration::from_millis(ms), f).await.unwrap_or_else(|_| panic!("{what}: not within {ms} ms"))
}

const ENDLESS: &str = "while true do end";

fn is_busy(r: &Reply) -> bool {
    matches!(r, Reply::Error(e) if e.starts_with("BUSY "))
}

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

/// More clients wait for a script to end than a core has threads for. Those of another database run theirs all the same, and the first
/// ones hear BUSY once that's due, and can end it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_waits_for_a_script_takes_no_thread() {
    let _one = ONE.lock().await;
    let (_a, one) = start("many", 2_500).await;
    let (_b, two) = start("other", 5_000).await;
    let (mut runs, mut other) = (client(&one).await, client(&two).await);
    assert_eq!(other.cmd(["EVAL", "return 1", "0"]).await.unwrap(), Reply::Int(1));
    let mut all = Vec::new();
    for _ in 0..600 {
        all.push(client(&one).await);
    }
    let before = threads();
    runs.send(["EVAL", ENDLESS, "0"]).await.unwrap();
    let began = Instant::now();
    tokio::time::sleep(Duration::from_millis(50)).await;
    for c in &mut all {
        c.send(["EVAL", "return 2", "0"]).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let more = threads().saturating_sub(before);
    within(800, "the other database's script", async { assert_eq!(other.cmd(["EVAL", "return 3", "0"]).await.unwrap(), Reply::Int(3)) }).await;
    assert!(began.elapsed() < Duration::from_millis(2_400), "it was asked while nobody had heard BUSY yet");
    assert!(more <= 4, "{more} threads more for 600 who wait");
    for c in &mut all {
        let r = within(4_000, "BUSY", c.read()).await.unwrap();
        assert!(is_busy(&r), "{r:?}");
    }
    assert!(began.elapsed() < Duration::from_millis(4_000), "{:?}", began.elapsed());
    assert_eq!(within(1_000, "SCRIPT KILL", all[0].cmd(["SCRIPT", "KILL"])).await.unwrap(), Reply::Ok);
    assert!(matches!(within(1_000, "its end", runs.read()).await.unwrap(), Reply::Error(e) if e.contains("killed")));
    assert_eq!(within(1_000, "the next one", all[1].cmd(["EVAL", "return 4", "0"])).await.unwrap(), Reply::Int(4));
}

/// Who came first goes first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scripts_of_a_database_run_in_the_order_they_came() {
    let _one = ONE.lock().await;
    let (_a, one) = start("order", 5_000).await;
    let mut runs = client(&one).await;
    let mut all = Vec::new();
    for _ in 0..40 {
        all.push(client(&one).await);
    }
    runs.send(["EVAL", "local t = redis.call('TIME') local stop = t[1] * 1000 + t[2] / 1000 + 800 while true do t = redis.call('TIME') if t[1] * 1000 + t[2] / 1000 > stop then return 1 end end", "0"]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    for (i, c) in all.iter_mut().enumerate() {
        c.send(["EVAL", "return redis.call('RPUSH', KEYS[1], ARGV[1])", "1", "l", &i.to_string()]).await.unwrap();
        // (One after the other, as far as the server sees it.)
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for (i, c) in all.iter_mut().enumerate() {
        assert_eq!(within(5_000, "its turn", c.read()).await.unwrap(), Reply::Int(i as i64 + 1));
    }
    assert_eq!(within(5_000, "the first one", runs.read()).await.unwrap(), Reply::Int(1));
}

/// Somebody who leaves while they wait, or whose script runs, keeps nobody's place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_leaves_keeps_no_place() {
    let _one = ONE.lock().await;
    let (_a, one) = start("leaves", 300).await;
    for _ in 0..3 {
        let (mut runs, mut waits, mut kills) = (client(&one).await, client(&one).await, client(&one).await);
        runs.send(["EVAL", ENDLESS, "0"]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        waits.send(["EVAL", "return 1", "0"]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop((waits, runs));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(within(2_000, "SCRIPT KILL", kills.cmd(["SCRIPT", "KILL"])).await.unwrap(), Reply::Ok);
        assert_eq!(within(2_000, "the next one", kills.cmd(["EVAL", "return 2", "0"])).await.unwrap(), Reply::Int(2));
    }
}

/// However many databases somebody has, others' scripts run. Theirs wait for each other then, and hear why; whatever else they ask for is
/// answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_databases_of_one_account_leave_room_for_others() {
    let _one = ONE.lock().await;
    let places = Arc::<redis_server::long::Places>::default();
    places.accounts(|db| Some(db.split('-').next().unwrap().to_string()));
    let mut theirs = Vec::new();
    for i in 0..redis_server::long::THREADS + 2 {
        let (db, addr) = start(&format!("theirs-{i}"), 300).await;
        db.long.set(places.clone());
        let mut runs = client(&addr).await;
        runs.send(["EVAL", ENDLESS, "0"]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        theirs.push((db, addr, runs));
    }
    let (_o, other) = start("other-1", 300).await;
    _o.long.set(places.clone());
    let mut other = client(&other).await;
    within(2_000, "somebody else's script", async { assert_eq!(other.cmd(["EVAL", "return 1", "0"]).await.unwrap(), Reply::Int(1)) }).await;
    let (_, last, runs) = theirs.last_mut().unwrap();
    let mut beside = client(last).await;
    assert_eq!(within(1_000, "SET", beside.cmd(["SET", "k", "v"])).await.unwrap(), Reply::Ok);
    beside.send(["EVAL", "return 1", "0"]).await.unwrap();
    let r = within(8_000, "why it doesn't run", runs.read()).await.unwrap();
    assert!(matches!(&r, Reply::Error(e) if e.starts_with("BUSY Scripts of your other databases")), "{r:?}");
    assert!(is_busy(&within(8_000, "the next one", beside.read()).await.unwrap()));
    // One of them is ended: there's room again.
    let mut kills = to_busy(&theirs[0].1).await;
    assert_eq!(within(2_000, "SCRIPT KILL", kills.cmd(["SCRIPT", "KILL"])).await.unwrap(), Reply::Ok);
    assert_eq!(within(2_000, "the one that had no room", beside.cmd(["EVAL", "return 2", "0"])).await.unwrap(), Reply::Int(2));
    for (_, addr, _) in &theirs[1..redis_server::long::THREADS] {
        assert_eq!(within(2_000, "SCRIPT KILL", to_busy(addr).await.cmd(["SCRIPT", "KILL"])).await.unwrap(), Reply::Ok);
    }
}

/// Scripts without an end on more databases than there are processors for. Each of them can be ended, others are answered, and a short script runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_a_full_core_every_script_can_be_ended() {
    let _one = ONE.lock().await;
    let places = Arc::<redis_server::long::Places>::default();
    places.accounts(|db| Some(db.split('-').next().unwrap().to_string()));
    let (o, other) = start("other-1", 300).await;
    o.long.set(places.clone());
    let mut other = client(&other).await;
    let mut all = Vec::new();
    for i in 0..5 {
        let (db, addr) = start(&format!("theirs-{i}"), 300).await;
        db.long.set(places.clone());
        let mut runs = client(&addr).await;
        runs.send(["EVAL", ENDLESS, "0"]).await.unwrap();
        all.push((db, addr, runs));
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    for i in 0..50 {
        within(1_000, "GET", other.cmd(["GET", "k"])).await.unwrap();
        assert_eq!(within(1_000, "a short script", other.cmd(["EVAL", "return 1", "0"])).await.unwrap(), Reply::Int(1), "{i}");
    }
    for (_, addr, runs) in &mut all {
        // (All of them are busy, also those that wait for their turn.)
        assert_eq!(within(1_000, "SCRIPT KILL", to_busy(addr).await.cmd(["SCRIPT", "KILL"])).await.unwrap(), Reply::Ok);
        assert!(matches!(within(1_000, "its end", runs.read()).await.unwrap(), Reply::Error(e) if e.contains("killed")));
    }
}

/// A script of commands that take long hardly gets through 100,000 instructions. It can be ended all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_script_of_slow_commands_can_be_ended() {
    let _one = ONE.lock().await;
    let (_a, one) = start("slow", 300).await;
    let mut runs = client(&one).await;
    for _ in 0..100 {
        let mut set = vec!["MSET".to_string()];
        (0..1_000).for_each(|_| set.extend([format!("k{:x}", redis_server::conn::next_client_id()), "v".into()]));
        runs.cmd(&set).await.unwrap();
    }
    for how in ["while true do redis.call('KEYS', 'none*') end", "while true do pcall(redis.call, 'KEYS', 'none*') end"] {
        runs.send(["EVAL", how, "0"]).await.unwrap();
        let mut kills = to_busy(&one).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let r = within(6_000, "BUSY", kills.cmd(["PING"])).await.unwrap();
        assert!(is_busy(&r), "{r:?}");
        assert_eq!(within(1_000, "SCRIPT KILL", kills.cmd(["SCRIPT", "KILL"])).await.unwrap(), Reply::Ok);
        assert!(matches!(within(3_000, "its end", runs.read()).await.unwrap(), Reply::Error(e) if e.contains("killed")), "{how}");
    }
}

/// Without `busy-reply-threshold` nobody hears BUSY, but a script can be ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_never_says_busy_ends_a_script() {
    let _one = ONE.lock().await;
    let (_a, one) = start("never", 0).await;
    let (mut runs, mut waits, mut kills) = (client(&one).await, client(&one).await, client(&one).await);
    runs.send(["EVAL", ENDLESS, "0"]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    waits.send(["GET", "k"]).await.unwrap();
    assert_eq!(within(8_000, "SCRIPT KILL", kills.cmd(["SCRIPT", "KILL"])).await.unwrap(), Reply::Ok);
    assert!(matches!(within(1_000, "its end", runs.read()).await.unwrap(), Reply::Error(e) if e.contains("killed")));
    assert_eq!(within(1_000, "who waited", waits.read()).await.unwrap(), Reply::Nil);
}

/// Who may not do something hears that, and not BUSY, and ends no script.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_may_not_end_a_script_doesnt() {
    let _one = ONE.lock().await;
    for (id, busy_after) in [("rights", 200), ("rights-never", 0)] {
        let (_a, one) = start(id, busy_after).await;
        let (mut runs, mut theirs, mut kills) = (client(&one).await, client(&one).await, client(&one).await);
        assert_eq!(kills.cmd(["ACL", "SETUSER", "reads", "on", ">pw", "~*", "+@read", "+auth"]).await.unwrap(), Reply::Ok);
        assert_eq!(theirs.cmd(["AUTH", "reads", "pw"]).await.unwrap(), Reply::Ok);
        runs.send(["EVAL", ENDLESS, "0"]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        // (As Valkey answers. Without a threshold nobody else hears anything before the script's end.)
        let denied = |what: &str| Reply::error(format!("NOPERM User reads has no permissions to run the '{what}' command"));
        for (asks, hears) in [(["SCRIPT", "KILL"], denied("script|kill")), (["FUNCTION", "KILL"], denied("function|kill"))] {
            assert_eq!(within(8_000, "NOPERM", theirs.cmd(asks)).await.unwrap(), hears);
        }
        if busy_after > 0 {
            for (asks, hears) in [
                (&["FUNCTION", "STATS"][..], denied("function|stats")),
                (&["SET", "k", "v"], denied("set")),
                (&["SET", "k"], Reply::error("ERR wrong number of arguments for 'set' command")),
                (&["EVAL", "return 1", "0"], denied("eval")),
            ] {
                assert_eq!(within(1_000, "NOPERM", theirs.cmd(asks)).await.unwrap(), hears);
            }
            assert!(is_busy(&within(1_000, "BUSY", theirs.cmd(["GET", "k"])).await.unwrap()));
        }
        assert_eq!(within(8_000, "SCRIPT KILL", kills.cmd(["SCRIPT", "KILL"])).await.unwrap(), Reply::Ok);
        assert!(matches!(within(1_000, "its end", runs.read()).await.unwrap(), Reply::Error(e) if e.contains("killed")));
    }
}
