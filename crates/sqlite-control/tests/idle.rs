//! What databases cost that nobody uses (docs/databases/README.md, "The budget"): nothing on the
//! node, and no request to object storage. `ROLL_IDLE_DATABASES=10000 ROLL_IDLE_SECONDS=60` is the
//! whole budget; by default a tenth of it in a few seconds, against a tenth of the bound. With 0
//! databases it measures a node that never had one, to compare with.
//! `ROLL_IDLE_WHO=1` says who allocated what is still held (slowly: it takes a stack for each allocation).

mod common;
#[path = "../../tenant-control/tests/idle/mod.rs"]
mod idle;

use common::Shared;
use idle::{asked, live, process, who};
use futures::StreamExt;
use serde_json::json;
use std::time::{Duration, Instant};
use tenant_control::{Allowance, For, Limits, Payer};

sqlite_worker::test_worker!();

#[global_allocator]
static ALLOCATOR: idle::Counting = idle::Counting;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn databases_nobody_uses_cost_nothing() {
    if sqlite_worker::is_worker() {
        return;
    }
    let (databases, seconds) = (asked("ROLL_IDLE_DATABASES", 1_000), asked("ROLL_IDLE_SECONDS", 5));
    let shared = Shared::new("sqlite_idle");
    let n = shared.node_with("test", Duration::from_millis(500)).await;
    // Each has an account of its own, with a plan's limits, as on the fleet.
    let c = &n.sqlite.control;
    c.paid_by(Box::new(|id| Ok(Some(Payer { account: format!("usr_{id}"), percent: 100 }))));
    c.allowances(Box::new(|of| Ok(match of {
        For::Account(a) => Some(Allowance { account: a.into(), plan: "free".into(), limits: Some(Limits::new(100, 500 << 20, 3)), capped: false }),
        _ => None,
    })));
    // Each made and used once, then all of them let go and counted.
    let last = parking_lot::Mutex::new(String::new());
    let use_once = async |count: u64| {
        futures::stream::iter(0..count)
            .for_each_concurrent(16, |i| {
                let (n, last) = (&n, &last);
                async move {
                    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": format!("d{i}"), "token": false })).await;
                    let statements = json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1)" }] });
                    n.ok("POST", &format!("/v1/sqlite/databases/{}/query", d["id"].as_str().unwrap()), statements).await;
                    *last.lock() = d["id"].as_str().unwrap().to_string();
                }
            })
            .await;
        let started = Instant::now();
        while n.sqlite.engine.open_now() > 0 {
            assert!(started.elapsed() < Duration::from_secs(30), "{} databases are still open", n.sqlite.engine.open_now());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        n.sqlite.control.usage.flush().await;
        assert_eq!(n.sqlite.control.usage.pending(), 0);
        // (A minute later, when nothing was used any more.)
        n.sqlite.control.usage.flush().await;
        assert_eq!(n.sqlite.control.accounts_known(), 0);
    };
    // What a node has once it was in use: its pools and caches of everything but databases.
    use_once(if databases == 0 { 0 } else { 64 }).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let empty = live();
    if asked("ROLL_IDLE_WHO", 0) > 0 {
        who::start();
    }
    let started = Instant::now();
    use_once(databases).await;
    println!("{databases} databases made, used and let go in {:.1?}", started.elapsed());

    tokio::time::sleep(Duration::from_secs(2)).await;
    let (before, held) = (n.sqlite.control.log.stats(), live() - empty);
    println!("{held} bytes held for {databases} idle databases");
    who::print();
    let (_, cpu) = process();
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let (rss, after) = process();
    println!("{} ms of processor time in {seconds} s, {rss} KiB resident, {} bytes allocated", after - cpu, live());
    assert_eq!(n.sqlite.control.log.stats(), before, "an idle node asked object storage for something");
    // (The notes of who holds what are held too.)
    let bound = (2 << 20) * databases as i64 / 10_000 + (64 << 10);
    assert!(held < bound || asked("ROLL_IDLE_WHO", 0) > 0, "{held} bytes held for {databases} idle databases");
    if databases > 0 {
        let started = Instant::now();
        n.ok("POST", &format!("/v1/sqlite/databases/{}/query", last.lock()), json!({ "sql": "SELECT a FROM t" })).await;
        let (one, now) = (started.elapsed(), n.sqlite.control.log.stats());
        println!("the first answer of one that slept after {one:.1?}, with {} GET and {} PUT", now.gets - before.gets, now.puts - before.puts);
    }
}
