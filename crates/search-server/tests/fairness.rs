//! A noisy tenant can't starve a quiet one: requests run in node-wide slots granted
//! round-robin across clusters, and each tenant's own budgets (in flight, rate, bytes) turn its
//! excess away with 429. Writes hold at most a quarter of the slots, so searches never queue
//! behind the node's bulk work, and one tenant alone may hold all of those.

// Spawned tasks hold the node's request futures, which hold reqwest's HTTP/2 client state (h2,
// on in builds with crates that enable it); their `Send` proof nests past the default 128.
#![recursion_limit = "256"]

mod common;

use common::{basic, send, start};
use search_server::{ListenOptions, NodeConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn bulk(n: usize, tag: usize) -> Vec<u8> {
    let mut b = String::new();
    for i in 0..n {
        b.push_str(&format!("{{\"index\":{{}}}}\n{{\"title\":\"document {i} of batch {tag} with some words to analyze\",\"n\":{i},\"tags\":[\"a\",\"b\",\"c\"]}}\n"));
    }
    b.into_bytes()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quiet_tenant_is_served_while_a_noisy_one_saturates_the_node() {
    let t = start(NodeConfig { max_running: 2, ..NodeConfig::default() }, ListenOptions::default()).await;
    let noisy = basic("c1", "pw1");
    let quiet = basic("c2", "pw2");
    let json = ("Content-Type", "application/x-ndjson");
    let body = bulk(400, 0);
    // One heavy request alone.
    let r = send(t.addr, "POST", "/n/_bulk", &[("Authorization", &noisy), json], &body).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let started = Instant::now();
    let r = send(t.addr, "POST", "/n/_bulk", &[("Authorization", &noisy), json], &body).await;
    assert_eq!(r.status, 200);
    let alone = started.elapsed();
    send(t.addr, "GET", "/", &[("Authorization", &quiet)], b"").await;

    // 24 connections of the noisy tenant send heavy requests back to back.
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicU64::new(0));
    let mut flood = Vec::new();
    for c in 0..24 {
        let (stop, done, noisy, body) = (stop.clone(), done.clone(), noisy.clone(), body.clone());
        let addr = t.addr;
        flood.push(tokio::spawn(async move {
            let _ = c;
            while !stop.load(Ordering::Relaxed) {
                let r = send(addr, "POST", "/n/_bulk", &[("Authorization", &noisy), ("Content-Type", "application/x-ndjson")], &body).await;
                assert!(r.status == 200 || r.status == 429, "{}", r.status);
                done.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }
    // Let the flood build its queue.
    tokio::time::sleep(alone * 4 + Duration::from_millis(50)).await;
    // Its requests queue for its write pool (holding no running slot) or for a running slot.
    let sched = t.node.scheduler().unwrap();
    let pool = send(t.addr, "GET", "/_cat/thread_pool/write?h=queue", &[("Authorization", &noisy)], b"").await;
    let pool_queue: usize = pool.text().trim().parse().unwrap_or(0);
    assert!(sched.waiting() + pool_queue > 4, "the noisy tenant queues ({} waiting for a slot, {pool_queue} for its pool)", sched.waiting());
    let mut worst = Duration::ZERO;
    for _ in 0..10 {
        let s = Instant::now();
        let r = send(t.addr, "GET", "/_cluster/health", &[("Authorization", &quiet)], b"").await;
        assert_eq!(r.status, 200);
        worst = worst.max(s.elapsed());
    }
    stop.store(true, Ordering::Relaxed);
    for f in flood {
        f.await.unwrap();
    }
    assert!(done.load(Ordering::Relaxed) > 0);
    // A quiet request waits for at most about one running heavy request, not the whole queue.
    let bound = alone * 3 + Duration::from_millis(200);
    assert!(worst < bound, "quiet tenant waited {worst:?} (one heavy request alone: {alone:?})");
}

/// Several tenants bulk-index at once, as many as fill a node's slots (here one write slot,
/// so each cluster runs one write at a time): a search, of one of those tenants too, takes a slot
/// writes may not hold instead of waiting for their turns (docs/benchmarks/search.md,
/// "Searches ahead of bulk").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn searches_never_wait_behind_the_nodes_writes() {
    let t = start(NodeConfig { max_running: 2, ..NodeConfig::default() }, ListenOptions::default()).await;
    let tenants: Vec<String> = (3..8).map(|i| format!("c{i}")).collect();
    for c in &tenants {
        t.catalog.insert(search_server::ClusterSpec::new(c).with_password("pw"));
    }
    let auth: Vec<String> = tenants.iter().map(|c| basic(c, "pw")).collect();
    let json = ("Content-Type", "application/x-ndjson");
    let body = bulk(2000, 0);
    for a in &auth {
        let r = send(t.addr, "POST", "/n/_bulk?refresh=true", &[("Authorization", a), json], &body).await;
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let started = Instant::now();
    send(t.addr, "POST", "/n/_bulk", &[("Authorization", &auth[0]), json], &body).await;
    let alone = started.elapsed();

    // Two connections per tenant send bulks back to back.
    let stop = Arc::new(AtomicBool::new(false));
    let mut flood = Vec::new();
    for a in auth.iter().flat_map(|a| [a.clone(), a.clone()]) {
        let (stop, body, addr) = (stop.clone(), body.clone(), t.addr);
        flood.push(tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                let r = send(addr, "POST", "/n/_bulk", &[("Authorization", &a), ("Content-Type", "application/x-ndjson")], &body).await;
                assert!(r.status == 200 || r.status == 429, "{}", r.status);
            }
        }));
    }
    tokio::time::sleep(alone * 3 + Duration::from_millis(50)).await;
    let writes = t.node.write_scheduler().unwrap();
    assert!(writes.waiting() >= 2, "the tenants' writes queue for the writes' slots ({} waiting)", writes.waiting());
    let mut worst = Duration::ZERO;
    for _ in 0..10 {
        let s = Instant::now();
        let r = send(t.addr, "POST", "/n/_search?size=1", &[("Authorization", &auth[0]), ("Content-Type", "application/json")], b"{\"query\":{\"match\":{\"title\":\"words\"}}}").await;
        assert_eq!(r.status, 200, "{}", r.text());
        worst = worst.max(s.elapsed());
    }
    stop.store(true, Ordering::Relaxed);
    for f in flood {
        f.await.unwrap();
    }
    // Waiting for the writes' turns takes at least one heavy request; a search that doesn't
    // wait runs in a fraction of one.
    assert!(worst < alone, "a search waited {worst:?} behind the writes (one heavy request alone: {alone:?})");
}

/// Writes are work-conserving: a tenant alone runs as many bulks at once as the writes' share
/// of the node's slots, which its `write` pool reports, not one at a time
/// (docs/benchmarks/search.md, "Writes on idle CPU").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tenant_alone_writes_on_the_whole_write_share() {
    let t = start(NodeConfig { max_running: 16, ..NodeConfig::default() }, ListenOptions::default()).await;
    let auth = basic("c1", "pw1");
    let json = ("Content-Type", "application/x-ndjson");
    let body = bulk(2000, 0);
    let r = send(t.addr, "POST", "/n/_bulk", &[("Authorization", &auth), json], &body).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let writes = t.node.write_scheduler().unwrap().clone();
    assert_eq!(writes.capacity(), 4);
    let r = send(t.addr, "GET", "/_cat/thread_pool/write?h=size", &[("Authorization", &auth)], b"").await;
    assert_eq!(r.text().trim(), "4");

    let stop = Arc::new(AtomicBool::new(false));
    let mut flood = Vec::new();
    for _ in 0..6 {
        let (stop, body, auth, addr) = (stop.clone(), body.clone(), auth.clone(), t.addr);
        flood.push(tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                let r = send(addr, "POST", "/n/_bulk", &[("Authorization", &auth), ("Content-Type", "application/x-ndjson")], &body).await;
                assert_eq!(r.status, 200, "{}", r.text());
            }
        }));
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut most = 0;
    while most < writes.capacity() && Instant::now() < deadline {
        most = most.max(writes.running());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    stop.store(true, Ordering::Relaxed);
    for f in flood {
        f.await.unwrap();
    }
    assert_eq!(most, writes.capacity(), "a lone tenant's bulks ran at most {most} at once");
}

#[tokio::test]
async fn in_flight_bytes_are_budgeted_per_tenant() {
    let t = start(NodeConfig::default(), ListenOptions::default()).await;
    let mut spec = search_server::ClusterSpec::new("c1").with_password("pw1");
    spec.max_in_flight_bytes = Some(1000);
    t.catalog.insert(spec);
    let auth = basic("c1", "pw1");
    // A stalled upload holds its declared bytes...
    let mut stalled = tokio::net::TcpStream::connect(t.addr).await.unwrap();
    use tokio::io::AsyncWriteExt;
    stalled
        .write_all(format!("POST /i/_doc HTTP/1.1\r\nHost: x\r\nAuthorization: {auth}\r\nContent-Type: application/json\r\nContent-Length: 900\r\n\r\n{{").as_bytes())
        .await
        .unwrap();
    let in_flight = || t.node.get_loaded("c1").map_or(0, |l| l.bytes_in_flight());
    let deadline = Instant::now() + Duration::from_secs(5);
    while in_flight() < 900 {
        assert!(Instant::now() < deadline, "the stalled upload is reserved");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // ...so the next large one is rejected like Elasticsearch's indexing pressure,
    let big = format!("{{\"f\":\"{}\"}}", "x".repeat(300));
    let r = send(t.addr, "POST", "/i/_doc", &[("Authorization", &auth), ("Content-Type", "application/json")], big.as_bytes()).await;
    assert_eq!(r.status, 429, "{}", r.text());
    assert!(r.text().contains("rejected execution of coordinating operation"), "{}", r.text());
    // ...while another tenant is unaffected.
    let r = send(t.addr, "POST", "/i/_doc", &[("Authorization", &basic("c2", "pw2")), ("Content-Type", "application/json")], big.as_bytes()).await;
    assert_eq!(r.status, 201, "{}", r.text());
    drop(stalled);
    while in_flight() > 0 {
        assert!(Instant::now() < deadline, "a closed upload gives its bytes back");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let r = send(t.addr, "POST", "/i/_doc", &[("Authorization", &auth), ("Content-Type", "application/json")], big.as_bytes()).await;
    assert_eq!(r.status, 201, "{}", r.text());
}
