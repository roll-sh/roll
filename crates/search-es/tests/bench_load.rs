//! What ordinary requests cost when many come at once, on a server's runtime with two threads (run with
//! `--release -- --ignored --nocapture`): a second and a half of each kind, its rate, its latency, and the threads and memory of the process.

use search_es::{Cluster, EsRequest};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

const AT_ONCE: usize = 16;
const FOR: Duration = Duration::from_millis(1500);

fn of_process(key: &str) -> usize {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    s.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)).unwrap().parse().unwrap()
}

/// The processor time of the process, in seconds, in steps of 10 ms. (Less at the mercy of what else the machine does than a rate.)
fn processor() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap();
    s.rsplit(')').next().unwrap().split_whitespace().skip(11).take(2).map(|t| t.parse::<f64>().unwrap()).sum::<f64>() / 100.0
}

fn bulk(from: usize, n: usize) -> String {
    (from..from + n).map(|i| format!("{{\"index\":{{}}}}\n{{\"k\":\"k{}\",\"n\":{i},\"s\":\"some words of text number {i} and word{}\"}}\n", i % 100, i % 1000)).collect()
}

async fn ask(c: &Arc<Cluster>, method: &str, uri: &str, body: String) -> u16 {
    let mut r = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body) };
    if uri.contains("_bulk") || uri.contains("_msearch") {
        r.headers = vec![("content-type".into(), "application/x-ndjson".into())];
    }
    search_es::rest::handle_shared(c, r).await.status
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn ordinary_requests_at_once() {
    let c = Arc::new(Cluster::in_memory("bench").await);
    let index = r#"{"settings":{"number_of_shards":1,"refresh_interval":"-1"},"mappings":{"properties":{"k":{"type":"keyword"},"n":{"type":"long"},"s":{"type":"text"}}}}"#;
    for i in ["read", "one", "many", "upd"] {
        assert_eq!(ask(&c, "PUT", &format!("/{i}"), index.into()).await, 200);
    }
    for i in 0..40 {
        ask(&c, "POST", "/read/_bulk", bulk(i * 1000, 1000)).await;
    }
    for i in 0..1000 {
        ask(&c, "PUT", &format!("/upd/_doc/{i}"), r#"{"n":1}"#.into()).await;
        ask(&c, "PUT", &format!("/read/_doc/{i}"), r#"{"n":1}"#.into()).await;
    }
    ask(&c, "POST", "/read/_refresh", String::new()).await;
    type Ask = fn(usize) -> (&'static str, String, String);
    let kinds: [(&str, Ask); 11] = [
        ("GET /", |_| ("GET", "/".into(), String::new())),
        ("GET _doc", |i| ("GET", format!("/read/_doc/{}", i % 1000), String::new())),
        ("POST _doc", |i| ("POST", "/one/_doc".into(), format!(r#"{{"k":"a","n":{i},"s":"some words of text"}}"#))),
        ("_bulk of 20", |i| ("POST", "/many/_bulk".into(), bulk(i * 20, 20))),
        ("_update, script", |i| ("POST", format!("/upd/_update/{}?retry_on_conflict=9", i % 1000), r#"{"script":"ctx._source.n += 1"}"#.into())),
        ("match, top 10", |i| ("POST", "/read/_search".into(), format!(r#"{{"query":{{"match":{{"s":"word{}"}}}}}}"#, i % 1000))),
        ("_msearch of 3", |i| ("POST", "/read/_msearch".into(), (0..3).map(|j| format!("{{}}\n{{\"query\":{{\"match\":{{\"s\":\"word{}\"}}}}}}\n", (i + j) % 1000)).collect())),
        ("_analyze", |_| ("POST", "/_analyze".into(), r#"{"analyzer":"standard","text":"some words of text"}"#.into())),
        ("GET _mapping", |_| ("GET", "/read/_mapping".into(), String::new())),
        ("PUT _settings", |i| ("PUT", "/one/_settings".into(), format!(r#"{{"index.max_result_window":{}}}"#, 10_000 + i % 7))),
        ("PUT and DELETE index", |i| (if i % 2 == 0 { "PUT" } else { "DELETE" }, format!("/new{}", i / 2), String::new())),
    ];
    for (name, make) in kinds {
        let (next, began, cpu) = (Arc::new(AtomicUsize::new(0)), Instant::now(), processor());
        // (Two that belong together stay with one asker.)
        let pairs = name.starts_with("PUT and");
        let askers: Vec<_> = (0..AT_ONCE)
            .map(|_| {
                let (c, next) = (c.clone(), next.clone());
                tokio::spawn(async move {
                    let (mut took, mut most) = (Vec::new(), 0);
                    while began.elapsed() < FOR {
                        let i = next.fetch_add(if pairs { 2 } else { 1 }, Relaxed);
                        for i in i..i + if pairs { 2 } else { 1 } {
                            let (method, uri, body) = make(i);
                            let t = Instant::now();
                            let status = ask(&c, method, &uri, body).await;
                            took.push(t.elapsed());
                            assert!(status < 300, "{name}: {method} {uri}: {status}");
                        }
                        if took.len() % 64 < 2 {
                            most = most.max(of_process("Threads:"));
                        }
                    }
                    (took, most)
                })
            })
            .collect();
        let (mut took, mut threads) = (Vec::new(), 0);
        for a in askers {
            let (t, m) = a.await.unwrap();
            took.extend(t);
            threads = threads.max(m);
        }
        let (all, cpu) = (began.elapsed(), processor() - cpu);
        took.sort_unstable();
        let at = |p: f64| took[((took.len() - 1) as f64 * p) as usize].as_secs_f64() * 1e3;
        println!("{name:<22} {:>8.0} /s  processor {:>7.1} us  p50 {:>7.3} ms  p99 {:>7.3} ms  threads {threads:>3}  memory {:>4} MB", took.len() as f64 / all.as_secs_f64(), cpu * 1e6 / took.len() as f64, at(0.5), at(0.99), of_process("VmRSS:") / 1024);
    }
}

/// How long a small search waits while documents that take some milliseconds each come without a pause, twice as many as threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn ordinary_search_beside_documents() {
    let c = Arc::new(Cluster::in_memory("bench").await);
    for i in 0..1000 {
        ask(&c, "PUT", &format!("/read/_doc/{i}"), r#"{"n":1}"#.into()).await;
    }
    ask(&c, "POST", "/read/_refresh", String::new()).await;
    for (name, turns) in [("none", 0), ("short", 20_000), ("long", 400_000)] {
        let p = format!(r#"{{"processors":[{{"script":{{"source":"long n = 0; for (int i = 0; i < {turns}; i++) {{ n += i % 7; }} ctx.n = n"}}}}]}}"#);
        assert_eq!(ask(&c, "PUT", &format!("/_ingest/pipeline/{name}"), p).await, 200);
        let began = Instant::now();
        let writers: Vec<_> = (0..4)
            .map(|_| {
                let (c, uri) = (c.clone(), format!("/one/_doc?pipeline={name}"));
                tokio::spawn(async move {
                    let mut n = 0u32;
                    while began.elapsed() < FOR * 2 {
                        assert_eq!(ask(&c, "POST", &uri, r#"{"k":"a"}"#.into()).await, 201);
                        n += 1;
                    }
                    n
                })
            })
            .collect();
        let searcher = {
            let c = c.clone();
            tokio::spawn(async move {
                let mut took = Vec::new();
                while began.elapsed() < FOR * 2 {
                    let t = Instant::now();
                    assert_eq!(ask(&c, "POST", "/read/_search", r#"{"query":{"term":{"n":1}},"size":1}"#.into()).await, 200);
                    took.push(t.elapsed());
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                took.sort_unstable();
                took
            })
        };
        let mut n = 0;
        for w in writers {
            n += w.await.unwrap();
        }
        let took = searcher.await.unwrap();
        let at = |p: f64| took[((took.len() - 1) as f64 * p) as usize].as_secs_f64() * 1e3;
        println!("beside {name:<6} documents {:>7.0} /s, one {:>6.2} ms; a search p50 {:>7.3} ms  p99 {:>7.3} ms  at most {:>7.3} ms", n as f64 / (FOR * 2).as_secs_f64(), (FOR * 2).as_secs_f64() * 2e3 / n as f64, at(0.5), at(0.99), at(1.0));
    }
}
