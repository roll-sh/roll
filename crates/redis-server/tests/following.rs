//! Following a server outside (REPLICAOF) at random moments: nodes that go, NO ONE, a replica's replica.

use bytes::Bytes;
use redis_engine::{Client, Config, Reply};
use redis_server::persist::{self, Objects, Shipper, ShipperConfig, Until};
use redis_server::repl::psync;
use redis_server::{Database, RdbCodec};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How many moments are tried.
const ROUNDS: u64 = 24;

fn run(db: &Database, line: &str) -> Reply {
    let args: Vec<Bytes> = line.split(' ').map(|s| Bytes::copy_from_slice(s.as_bytes())).collect();
    db.engine(0).call(&mut Client::new(1), &args).unwrap_reply()
}

fn state(db: &Database) -> BTreeMap<String, String> {
    let Reply::Array(keys) = run(db, "KEYS *") else { panic!() };
    keys.into_iter()
        .map(|k| {
            let Reply::Bulk(k) = k else { panic!("{k:?}") };
            let k = String::from_utf8_lossy(&k).into_owned();
            let v = format!("{:?}", run(db, &format!("GET {k}")));
            (k, v)
        })
        .collect()
}

fn keys(db: &Database) -> Vec<String> {
    state(db).into_keys().collect()
}

async fn shipper(name: &str, o: &Objects, flush_ms: u64) -> Arc<Shipper> {
    let cfg = ShipperConfig { flush_interval: Duration::from_millis(flush_ms), codec: Some(Arc::new(RdbCodec)), ..Default::default() };
    Shipper::start(name, o.clone(), cfg).await.unwrap()
}

async fn outside() -> (Arc<Database>, SocketAddr) {
    let db = Database::new("outside", Default::default(), 1);
    let at = redis_server::start_single(db.clone(), None).await.unwrap();
    for i in 0..50 {
        run(&db, &format!("SET out{i} x"));
    }
    (db, at)
}

fn connected(db: &Database) -> bool {
    db.upstream.lock().as_ref().and_then(|u| u.follower.upgrade()).is_some_and(|f| f.connected.load(Ordering::SeqCst))
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(20), "never: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn stored(o: &Objects, id: &str) -> Result<BTreeMap<String, String>, String> {
    let back = Database::new(id, Config::default(), 1);
    persist::restore_at(o, id, &back, Until::LATEST, Some(&RdbCodec)).await.map_err(|e| format!("can't be loaded: {e:#}"))?;
    Ok(state(&back))
}

/// The node dies at any moment of the copy (its runtime is dropped), or lives on and is fenced, while the
/// primary goes on writing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_is_whole_or_not_there_after_a_takeover() {
    let (mut old, mut new, mut ups, mut wrong) = (0, 0, 0, Vec::new());
    for r in 0..ROUNDS {
        let dies = r % 4 != 0;
        let o = persist::test_objects("follow-over");
        let (out, at) = outside().await;
        let stop = Arc::new(AtomicBool::new(false));
        let writer = tokio::spawn({
            let (out, stop) = (out.clone(), stop.clone());
            async move {
                let mut n = 0;
                while !stop.load(Ordering::SeqCst) {
                    run(&out, &format!("SET n{n} 1"));
                    n += 1;
                    tokio::time::sleep(Duration::from_micros(500)).await;
                }
            }
        });
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let o1 = o.clone();
        let (_s, db, had) = rt
            .spawn(async move {
                let s = shipper("n1", &o1, if dies { 1 + r % 4 } else { 1000 }).await;
                let db = Database::new("a", Config::default(), 1);
                s.attach(&db, Default::default()).await.unwrap();
                for i in 0..r % 7 {
                    run(&db, &format!("SET own{i} 1"));
                }
                s.flush().await.unwrap();
                let had = state(&db);
                psync::follow(&db, at.ip().to_string(), at.port(), 0);
                (s, db, had)
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_micros(r * 7919 % 60_000)).await;
        let up = connected(&db);
        let durable = _s.durable("a").map_or(0, |d| *d.borrow());
        let rt = match dies {
            true => {
                rt.shutdown_background();
                None
            }
            false => Some(rt),
        };
        ups += u64::from(up);
        let s2 = shipper("n2", &o, 5).await;
        let mut got = Err("never attached".to_string());
        for _ in 0..5 {
            let back = Database::new("a", Config::default(), 1);
            match persist::restore(&o, &back, Some(&RdbCodec)).await {
                Err(e) => {
                    got = Err(format!("{e:#}"));
                    break;
                }
                Ok(m) => {
                    let end = m.end;
                    if s2.attach(&back, m).await.is_ok() {
                        got = Ok((back, end));
                        break;
                    }
                }
            }
        }
        match got {
            Err(e) => wrong.push(format!("round {r}: {e}")),
            Ok((back, end)) => {
                let has = state(&back);
                if end < durable {
                    wrong.push(format!("round {r}: durable up to {durable}, loaded up to {end}"));
                }
                if has == had && !(up && had.is_empty()) {
                    old += 1;
                    if up {
                        wrong.push(format!("round {r}: the link was up, and the copy isn't there"));
                    }
                } else {
                    new += 1;
                    let n = has.keys().filter(|k| k.starts_with('n')).count();
                    let whole = (0..50).all(|i| has.contains_key(&format!("out{i}"))) && (0..n).all(|i| has.contains_key(&format!("n{i}"))) && has.len() == 50 + n;
                    if !whole {
                        wrong.push(format!("round {r}: a mixture: {:?}", has.keys().take(8).collect::<Vec<_>>()));
                    }
                }
                run(&back, "SET mine 1");
                s2.flush().await.unwrap();
                match stored(&o, "a").await {
                    Ok(m) if m == state(&back) => {}
                    other => wrong.push(format!("round {r}: after a write there: {:?}", other.map(|m| m.len()))),
                }
                let archives = o.list("redis/db/").await.unwrap().iter().filter(|(k, _)| k.starts_with("redis/db/a.")).count();
                if archives > 0 {
                    wrong.push(format!("round {r}: a gap was found, {archives} archives"));
                }
            }
        }
        stop.store(true, Ordering::SeqCst);
        writer.await.unwrap();
        psync::stop_following(&db);
        if let Some(rt) = rt {
            rt.shutdown_background();
        }
    }
    eprintln!("{ROUNDS} takeovers: {old} before the copy, {new} after it, {ups} with the link up");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A replica of the replica, when that one takes a second copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_of_a_replica_takes_each_copy() {
    let mut wrong = Vec::new();
    for r in 0..4 {
        let (out, at) = outside().await;
        let o = persist::test_objects("follow-chain");
        let s = shipper("n1", &o, 3).await;
        let (a, b) = (Database::new("a", Config::default(), 1), Database::new("b", Config::default(), 1));
        s.attach(&a, Default::default()).await.unwrap();
        let of_a = redis_server::start_single(a.clone(), None).await.unwrap();
        psync::follow(&a, at.ip().to_string(), at.port(), 0);
        until("a connected", || connected(&a)).await;
        psync::follow(&b, of_a.ip().to_string(), of_a.port(), 0);
        until("b connected", || connected(&b)).await;
        run(&out, "SET one 1");
        until("b has it", || run(&b, "EXISTS one") == Reply::Int(1)).await;
        // Another server, as far as anybody can tell: other data, another history.
        {
            let mut e = out.engine(0);
            e.flush_all();
            for i in 0..40 {
                let _ = e.call(&mut Client::new(1), &["SET".into(), Bytes::from(format!("other{r}-{i}")), "y".into()]);
            }
            e.take_effects();
        }
        *out.replid.lock() = redis_server::database::new_replid();
        out.replicas_reset.notify_waiters();
        until("a has the other's", || run(&a, "EXISTS one") == Reply::Int(0) && connected(&a)).await;
        run(&out, "SET two 1");
        let t = Instant::now();
        while state(&b) != state(&out) && t.elapsed() < Duration::from_secs(6) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if state(&b) != state(&out) || state(&a) != state(&out) {
            wrong.push(format!("round {r}: a {} b {} outside {}", keys(&a).len(), keys(&b).len(), keys(&out).len()));
        }
        for d in [&a, &b] {
            psync::unset_master(d);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// NO ONE at any moment of the copy, a write acknowledged after it, and the node is gone at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_one_holds_at_any_moment_of_a_copy() {
    let (_out, at) = outside().await;
    let (mut old, mut new, mut wrong) = (0, 0, Vec::new());
    for r in 0..ROUNDS {
        let o = persist::test_objects("follow-no-one");
        let s = shipper("n1", &o, 1 + r % 5).await;
        let db = Database::new("a", Config::default(), 1);
        s.attach(&db, Default::default()).await.unwrap();
        for i in 0..1 + r % 5 {
            run(&db, &format!("SET own{i} 1"));
        }
        if r % 3 == 0 {
            s.snapshot(&db, 86_400_000).await.unwrap();
        }
        // An ordinary snapshot somewhere in between, too.
        let other = tokio::spawn({
            let (s, db) = (s.clone(), db.clone());
            async move {
                run(&db, "SET ownlast 1");
                tokio::time::sleep(Duration::from_micros(r * 104_729 % 15_000)).await;
                let _ = s.snapshot(&db, 86_400_000).await;
            }
        });
        tokio::task::yield_now().await;
        psync::follow(&db, at.ip().to_string(), at.port(), 0);
        let (t, wait) = (Instant::now(), Duration::from_micros(r * 7919 % 25_000));
        while t.elapsed() < wait {
            tokio::task::yield_now().await;
        }
        psync::unset_master(&db);
        run(&db, "SET mine 1");
        let d = db.durability.lock().clone().unwrap();
        assert!(d.wait(db.stream_offset(), Some(Duration::from_secs(20))).await, "round {r}: never durable");
        let live = state(&db);
        if live.contains_key("out0") { new += 1 } else { old += 1 }
        // The next owner, with whatever else is on its way here.
        let back = Database::new("a", Config::default(), 1);
        match persist::restore(&o, &back, Some(&RdbCodec)).await {
            Ok(_) if state(&back) == live && live.contains_key("mine") => {}
            Ok(_) => wrong.push(format!("round {r}: live {:?}\n  stored {:?}", live.keys(), keys(&back))),
            Err(e) => wrong.push(format!("round {r}: {e:#}")),
        }
        let _ = other.await;
    }
    eprintln!("{ROUNDS} times NO ONE: {old} before the copy, {new} after it");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A primary whose data can't be read here (a newer format, a function library that doesn't end) makes one
/// copy, and not one after the other. INFO says why, and the database keeps what it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn data_that_cant_be_read_is_asked_for_once() {
    use redis_engine::rdb::RdbWriter;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let rdb = |code: Option<&str>| {
        let mut out = Vec::new();
        let mut w = RdbWriter::new(&mut out, &[]).unwrap();
        if let Some(c) = code {
            w.function(c.as_bytes()).unwrap();
        }
        w.finish().unwrap();
        out
    };
    let mut newer = rdb(None);
    newer[5..9].copy_from_slice(b"0999");
    let slow = rdb(Some("#!lua name=slow\nlocal n = 0\nwhile true do n = n + 1 end\nredis.register_function('f', function() return 1 end)"));
    let mut wrong = Vec::new();
    for (what, data) in [("a newer RDB", newer), ("a function library that doesn't end", slow)] {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        let copies = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let made = copies.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let (data, made) = (data.clone(), made.clone());
                tokio::spawn(async move {
                    let mut buf = vec![0; 4096];
                    while let Ok(n) = s.read(&mut buf).await {
                        if n == 0 {
                            return;
                        }
                        let asked = String::from_utf8_lossy(&buf[..n]).to_uppercase();
                        if asked.contains("PSYNC\r\n") {
                            made.fetch_add(1, Ordering::SeqCst);
                            let mut a = format!("+FULLRESYNC {} 100\r\n${}\r\n", "a".repeat(40), data.len()).into_bytes();
                            a.extend_from_slice(&data);
                            s.write_all(&a).await.unwrap();
                        } else if asked.contains("PING") || asked.contains("REPLCONF") {
                            s.write_all(if asked.contains("PING") { b"+PONG\r\n" } else { b"+OK\r\n" }).await.unwrap();
                        }
                    }
                });
            }
        });
        let db = Database::new("a", Config::default(), 1);
        run(&db, "SET own 1");
        let f = psync::follow(&db, at.ip().to_string(), at.port(), 0);
        tokio::time::sleep(Duration::from_secs(3)).await;
        let (n, says) = (copies.load(Ordering::SeqCst), f.refused.lock().clone());
        f.stop();
        if n != 1 || says.is_none() || keys(&db) != ["own"] {
            wrong.push(format!("{what}: {n} copies, {says:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
