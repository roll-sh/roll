//! A noisy tenant can't starve a quiet one: requests run in node-wide slots granted
//! round-robin across clusters, and each tenant's own budgets (in flight, rate, bytes) turn its
//! excess away with 429. Writes hold at most a quarter of the slots (two of four on a small
//! node), so searches never queue behind the node's bulk work, and one tenant alone may hold all
//! of those but one. Writes that wait on a remote service hold none.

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

/// Writes are work-conserving: a tenant alone runs as many bulks at once as all but one of the
/// writes' share of the node's slots, not one at a time, while its `write` pool reports the size
/// of one processor (the host stays hidden) (docs/benchmarks/search.md, "Writes on idle CPU").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tenant_alone_writes_on_all_but_one_write_slot() {
    let t = start(NodeConfig { max_running: 16, ..NodeConfig::default() }, ListenOptions::default()).await;
    let auth = basic("c1", "pw1");
    let json = ("Content-Type", "application/x-ndjson");
    let body = bulk(2000, 0);
    let r = send(t.addr, "POST", "/n/_bulk", &[("Authorization", &auth), json], &body).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let writes = t.node.write_scheduler().unwrap().clone();
    assert_eq!(writes.capacity(), 4);
    let r = send(t.addr, "GET", "/_cat/thread_pool/write?h=size,queue_size", &[("Authorization", &auth)], b"").await;
    assert_eq!(r.text().split_whitespace().collect::<Vec<_>>(), ["1", "10000"]);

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
    while most < writes.capacity() - 1 && Instant::now() < deadline {
        most = most.max(writes.running());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    stop.store(true, Ordering::Relaxed);
    for f in flood {
        f.await.unwrap();
    }
    assert_eq!(most, writes.capacity() - 1, "a lone tenant's bulks ran at most {most} at once");
}

/// An embeddings endpoint whose calls after the first (the endpoint's validation) are answered
/// only once `release` is set (one unit vector, base64 floats, as OpenAI answers).
struct Endpoint {
    url: String,
    /// Calls it held.
    held: Arc<AtomicU64>,
    /// Held calls whose caller closed the connection before `release`.
    closed: Arc<AtomicU64>,
    release: tokio::sync::watch::Sender<bool>,
}

async fn held_endpoint() -> Endpoint {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/embeddings", listener.local_addr().unwrap());
    let (release, released) = tokio::sync::watch::channel(false);
    let (held, closed) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let (counted, gone) = (held.clone(), closed.clone());
    tokio::spawn(async move {
        let mut calls = 0u64;
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            calls += 1;
            let (mut released, held, gone) = (released.clone(), counted.clone(), gone.clone());
            let hold = calls > 1;
            tokio::spawn(async move {
                let mut buf = [0u8; 65536];
                let _ = sock.read(&mut buf).await;
                if hold {
                    held.fetch_add(1, Ordering::SeqCst);
                    tokio::select! {
                        _ = released.wait_for(|r| *r) => {}
                        // The caller went away (its request was dropped).
                        n = sock.read(&mut buf) => {
                            if matches!(n, Ok(0) | Err(_)) {
                                gone.fetch_add(1, Ordering::SeqCst);
                                return;
                            }
                        }
                    }
                }
                // [1.0, 0.0, 0.0] as little-endian f32s.
                let body = r#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":"AACAPwAAAAAAAAAA"}],"model":"m"}"#;
                let _ = sock.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    Endpoint { url, held, closed, release }
}

/// Writes that wait on a remote service hold no slot: two tenants' `semantic_text` bulks wait on
/// their own endpoints, as many each as the node has write slots, and a third tenant's writes are
/// served meanwhile. Every bulk reaches its endpoint (none waits in its cluster's pool) and none
/// holds a write or running slot while it waits; they all finish once the endpoints answer. On the
/// fleet's 2-vCPU nodes (4 running slots, 2 for writes) and on 8 threads (16, 4). Before, the two
/// tenants together held every write slot (docs/search/architecture.md, "Waits on remote
/// services hold no slot").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_waiting_on_endpoints_hold_no_slot() {
    for max_running in [4, 16] {
        writes_waiting_on_endpoints_hold_no_slot_on(max_running).await;
    }
}

async fn writes_waiting_on_endpoints_hold_no_slot_on(max_running: usize) {
    let cfg = NodeConfig {
        max_running,
        unsealed_secrets: true,
        node_settings: vec![("roll.inference.allow_private_hosts".into(), "true".into())],
        ..NodeConfig::default()
    };
    let t = start(cfg, ListenOptions::default()).await;
    t.catalog.insert(search_server::ClusterSpec::new("c3").with_password("pw3"));
    let (slow, third) = ([basic("c1", "pw1"), basic("c2", "pw2")], basic("c3", "pw3"));
    let json = ("Content-Type", "application/json");
    let mut endpoints = Vec::new();
    for a in &slow {
        let e = held_endpoint().await;
        let put = format!(r#"{{"service":"openai","service_settings":{{"api_key":"sk","model_id":"emb","url":"{}"}}}}"#, e.url);
        let r = send(t.addr, "PUT", "/_inference/text_embedding/emb", &[("Authorization", a), json], put.as_bytes()).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let r = send(t.addr, "PUT", "/docs", &[("Authorization", a), json], br#"{"mappings":{"properties":{"body":{"type":"semantic_text","inference_id":"emb"}}}}"#).await;
        assert_eq!(r.status, 200, "{}", r.text());
        endpoints.push((e.held, e.release));
    }
    let r = send(t.addr, "PUT", "/other/_doc/0", &[("Authorization", &third), json], b"{}").await;
    assert_eq!(r.status, 201, "{}", r.text());

    let writes = t.node.write_scheduler().unwrap().clone();
    let running = t.node.scheduler().unwrap().clone();
    let mut bulks = Vec::new();
    for a in &slow {
        for _ in 0..writes.capacity() {
            let (a, addr) = (a.clone(), t.addr);
            bulks.push(tokio::spawn(async move {
                send(addr, "POST", "/docs/_bulk", &[("Authorization", &a), ("Content-Type", "application/x-ndjson")], b"{\"index\":{}}\n{\"body\":\"waits on its endpoint\"}\n").await
            }));
        }
    }
    let held = || endpoints.iter().map(|(h, _)| h.load(Ordering::SeqCst) as usize).sum::<usize>();
    // As many waits as write slots: before, that was every write slot.
    let deadline = Instant::now() + Duration::from_secs(10);
    while held() < writes.capacity() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(held() >= writes.capacity(), "{max_running} running slots: {} bulks reached their endpoints", held());
    let served = async {
        let r = send(t.addr, "PUT", "/other/_doc/1", &[("Authorization", &third), json], b"{}").await;
        assert_eq!(r.status, 201, "{}", r.text());
        let r = send(t.addr, "POST", "/other/_bulk", &[("Authorization", &third), ("Content-Type", "application/x-ndjson")], &bulk(10, 1)).await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    };
    tokio::time::timeout(Duration::from_secs(10), served)
        .await
        .unwrap_or_else(|_| panic!("{max_running} running slots: c3's writes waited behind c1's and c2's, which wait on their endpoints"));
    // Every bulk waits at its endpoint, none in its pool, and they hold no slot meanwhile.
    let all = 2 * writes.capacity();
    let deadline = Instant::now() + Duration::from_secs(10);
    while held() < all && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(held(), all, "{max_running} running slots: every bulk reaches its endpoint");
    assert_eq!((writes.running(), running.running()), (0, 0), "{max_running} running slots: waits hold no write or running slot");
    for (_, release) in &endpoints {
        release.send(true).unwrap();
    }
    for b in bulks {
        let r = b.await.unwrap();
        assert_eq!(r.status, 200, "{}", r.text());
        assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    }
    // Taken again and given back once answered: nothing held, nothing queued.
    assert_eq!((writes.running(), writes.waiting(), running.running(), running.waiting()), (0, 0, 0, 0));
}

/// A node with tenant `c1`'s `semantic_text` index `docs`, whose endpoint holds every call after
/// the first (the endpoint's own check) until released.
async fn semantic_docs() -> (common::TestNode, Endpoint, String) {
    let cfg = NodeConfig {
        max_running: 4,
        unsealed_secrets: true,
        node_settings: vec![("roll.inference.allow_private_hosts".into(), "true".into())],
        ..NodeConfig::default()
    };
    let t = start(cfg, ListenOptions::default()).await;
    let a1 = basic("c1", "pw1");
    let json = ("Content-Type", "application/json");
    let endpoint = held_endpoint().await;
    let put = format!(r#"{{"service":"openai","service_settings":{{"api_key":"sk","model_id":"emb","url":"{}"}}}}"#, endpoint.url);
    let r = send(t.addr, "PUT", "/_inference/text_embedding/emb", &[("Authorization", &a1), json], put.as_bytes()).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = send(t.addr, "PUT", "/docs", &[("Authorization", &a1), json], br#"{"mappings":{"properties":{"body":{"type":"semantic_text","inference_id":"emb"}}}}"#).await;
    assert_eq!(r.status, 200, "{}", r.text());
    (t, endpoint, a1)
}

/// Sends a write whose embedding the endpoint holds, drops its client mid-wait, checks the write
/// goes on (its endpoint call stays open, and its cluster stays loaded: the request is still in
/// flight), then lets the endpoint answer.
async fn drop_mid_wait(t: &common::TestNode, e: &Endpoint, auth: &str, method: &'static str, path: &'static str, content_type: &'static str, body: &'static [u8]) {
    let (a, addr) = (auth.to_string(), t.addr);
    let gone = tokio::spawn(async move { send(addr, method, path, &[("Authorization", &a), ("Content-Type", content_type)], body).await });
    let deadline = Instant::now() + Duration::from_secs(10);
    while e.held.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(e.held.load(Ordering::SeqCst), 1, "the write reached its endpoint");
    gone.abort();
    let _ = gone.await;
    // A server that cancels on a disconnect does so within milliseconds: its endpoint call closes.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(e.closed.load(Ordering::SeqCst), 0, "the write was cancelled with its client: its endpoint call closed");
    assert_eq!(t.node.get_loaded("c1").map(|l| l.in_flight()), Some(1), "the write is still in flight, so its cluster can't unload under it");
    e.release.send(true).unwrap();
}

/// Waits for `path` to be found, then for everything the dropped write held or queued for to come
/// back (the node's running and write slots, its cluster's write pool and in-flight count), which a
/// leak never does.
async fn landed_and_nothing_held(t: &common::TestNode, auth: &str, path: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while send(t.addr, "GET", path, &[("Authorization", auth)], b"").await.status != 200 {
        assert!(Instant::now() < deadline, "the dropped write never completed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (writes, running) = (t.node.write_scheduler().unwrap().clone(), t.node.scheduler().unwrap().clone());
    let node = || (writes.running(), writes.waiting(), running.running(), running.waiting());
    let in_flight = || t.node.get_loaded("c1").map_or(0, |l| l.in_flight());
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut pool;
    loop {
        // The node's slots first: the `_cat` request takes a running slot of its own.
        let quiet = node() == (0, 0, 0, 0) && in_flight() == 0;
        pool = send(t.addr, "GET", "/_cat/thread_pool/write?h=active,queue", &[("Authorization", auth)], b"").await.text();
        if quiet && pool.split_whitespace().eq(["0", "0"]) || Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(node(), (0, 0, 0, 0), "the node's write and running slots (held, waiting) after the client went");
    assert_eq!(in_flight(), 0, "the cluster's requests in flight after the write ended");
    assert_eq!(pool.split_whitespace().collect::<Vec<_>>(), ["0", "0"], "the write pool's slot (active, queue) after the client went");
}

/// A client that goes away while its `_bulk` waits on its endpoint: the bulk completes, as
/// Elasticsearch's does (`RestBulkAction` runs it on a plain, non-cancellable task), so every
/// item lands; once it ends nothing it held or queued for stays held (the node's running and
/// write slots, its cluster's write pool), and the tenant's next write goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_bulk_completes_and_gives_everything_back() {
    let (t, e, a1) = semantic_docs().await;
    let body = b"{\"index\":{\"_index\":\"docs\"}}\n{\"body\":\"its client goes away\"}\n{\"index\":{\"_index\":\"plain\",\"_id\":\"1\"}}\n{\"n\":1}\n";
    drop_mid_wait(&t, &e, &a1, "POST", "/_bulk", "application/x-ndjson", body).await;
    // The bulk goes on: both items land, the one after the wait too.
    landed_and_nothing_held(&t, &a1, "/plain/_doc/1").await;
    let r = tokio::time::timeout(Duration::from_secs(10), send(t.addr, "POST", "/docs/_bulk", &[("Authorization", &a1), ("Content-Type", "application/x-ndjson")], b"{\"index\":{}}\n{\"body\":\"the next write\"}\n")).await;
    let r = r.expect("the tenant's next write waited");
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    // The dropped bulk's document is there with the next one.
    let r = send(t.addr, "POST", "/docs/_refresh", &[("Authorization", &a1)], b"").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = send(t.addr, "GET", "/docs/_count", &[("Authorization", &a1)], b"").await;
    let count = serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["count"].as_u64();
    assert_eq!(count, Some(2), "{}", r.text());
    assert_eq!(e.closed.load(Ordering::SeqCst), 0, "the bulk's endpoint call was answered, not closed");
}

/// A client that goes away while its single-document write waits on its `semantic_text`
/// embedding: the document is indexed, as Elasticsearch indexes it (only searches stop with their
/// connection), and nothing the write held or queued for stays held once it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_doc_write_completes_and_gives_everything_back() {
    let (t, e, a1) = semantic_docs().await;
    drop_mid_wait(&t, &e, &a1, "PUT", "/docs/_doc/1", "application/json", br#"{"body":"its client goes away"}"#).await;
    landed_and_nothing_held(&t, &a1, "/docs/_doc/1").await;
    assert_eq!(e.closed.load(Ordering::SeqCst), 0, "the write's endpoint call was answered, not closed");
}

/// One tenant's bulks run at once on one shard: every one `create`s the same ids, and each id is
/// created exactly once, every other attempt is a 409, every seq_no is unique, and `_count`
/// matches (the shard's per-id lock, not the write pool, keeps them apart).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creates_on_one_shard_create_each_id_once() {
    let t = start(NodeConfig { max_running: 16, ..NodeConfig::default() }, ListenOptions::default()).await;
    let auth = basic("c1", "pw1");
    let r = send(t.addr, "PUT", "/n", &[("Authorization", &auth), ("Content-Type", "application/json")], br#"{"settings":{"number_of_shards":1}}"#).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let ids = 500;
    let mut body = String::new();
    for i in 0..ids {
        body.push_str(&format!("{{\"create\":{{\"_id\":\"{i}\"}}}}\n{{\"n\":{i}}}\n"));
    }
    let body = Arc::new(body.into_bytes());
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let (auth, body, addr) = (auth.clone(), body.clone(), t.addr);
        tasks.push(tokio::spawn(async move {
            let r = send(addr, "POST", "/n/_bulk", &[("Authorization", &auth), ("Content-Type", "application/x-ndjson")], &body).await;
            assert_eq!(r.status, 200, "{}", r.text());
            serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()
        }));
    }
    let mut created = std::collections::HashMap::<String, usize>::new();
    let mut seqs = std::collections::HashSet::new();
    let mut conflicts = 0;
    for t in tasks {
        let v = t.await.unwrap();
        for it in v["items"].as_array().unwrap() {
            let c = &it["create"];
            match c["status"].as_u64().unwrap() {
                201 => {
                    *created.entry(c["_id"].as_str().unwrap().to_string()).or_default() += 1;
                    assert!(seqs.insert(c["_seq_no"].as_i64().unwrap()), "seq_no {} given twice", c["_seq_no"]);
                }
                409 => conflicts += 1,
                s => panic!("unexpected status {s}: {c}"),
            }
        }
    }
    assert_eq!(created.len(), ids);
    assert!(created.values().all(|&n| n == 1), "an id was created twice");
    assert_eq!(conflicts, ids * 7);
    let r = send(t.addr, "POST", "/n/_refresh", &[("Authorization", &auth)], b"").await;
    assert_eq!(r.status, 200);
    let r = send(t.addr, "GET", "/n/_count", &[("Authorization", &auth)], b"").await;
    assert!(r.text().contains(&format!("\"count\":{ids}")), "{}", r.text());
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
