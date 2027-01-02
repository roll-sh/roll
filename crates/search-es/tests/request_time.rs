//! The node's cap on one request (`roll.search.max_time`) for requests that aren't searches: what only reads ends as a whole, what
//! writes says which documents didn't get done, and nobody else waits meanwhile.

use search_es::json::{Value, parse};
use search_es::{Cluster, EsRequest};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[global_allocator]
static ALLOC: search_painless::Counting<std::alloc::System> = search_painless::Counting(std::alloc::System);

const CAP: Duration = Duration::from_millis(500);
/// Long enough for a debug build on a busy machine, and far from what the requests here would take.
const SOON: Duration = Duration::from_secs(8);

/// Some hundred seconds and more, in one statement and a few.
const LONG: &str = "long n = 0; for (int i = 0; i < 1000; i++) { n += IntStream.range(0, 2000000).sum(); }";

async fn cluster() -> Arc<Cluster> {
    let mut cfg = search_es::ClusterConfig::new("time");
    cfg.node_settings.push((search_es::search::MAX_TIME.into(), format!("{}ms", CAP.as_millis())));
    Arc::new(Cluster::open(cfg, Arc::new(search_es::MemoryStore::new())).await.unwrap())
}

async fn call(c: &Arc<Cluster>, method: &str, uri: &str, body: String) -> (u16, String) {
    let mut r = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body) };
    if uri.contains("_bulk") {
        r.headers = vec![("content-type".into(), "application/x-ndjson".into())];
    }
    let resp = search_es::rest::handle_shared(c, r).await;
    (resp.status, String::from_utf8_lossy(&resp.body).into_owned())
}

/// The answer of a call that has to come [`SOON`]. One that doesn't ends the test binary: it would compute on.
async fn soon(c: &Arc<Cluster>, method: &'static str, uri: &'static str, body: String) -> (u16, String) {
    let (c, began) = (c.clone(), Instant::now());
    let asked = tokio::spawn(async move { call(&c, method, uri, body).await });
    match tokio::time::timeout(SOON, asked).await {
        Ok(r) => {
            println!("{method} {uri}: {:?}", began.elapsed());
            r.unwrap()
        }
        Err(_) => {
            eprintln!("{method} {uri} ran past {SOON:?}");
            std::process::abort();
        }
    }
}

fn script(source: &str) -> String {
    format!(r#"{{"script":{{"source":"{source}"}}}}"#)
}

/// Letters that a pattern with a loop in a loop goes through for seconds, `n` times.
fn letters(n: usize) -> String {
    format!("{}c", "a".repeat(26)).repeat(n)
}
const LOOPS: &str = "(?=(a+)+b)x|c";

/// A request that only reads is over when its time is, whatever it computes, as a search that has no partial answer is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_that_reads_ends_with_its_time() {
    let c = cluster().await;
    let sections = format!("{}{}", "{{#a}}".repeat(9), "{{/a}}".repeat(9));
    let analyzer = format!(r#"{{"tokenizer":"keyword","char_filter":[{{"type":"pattern_replace","pattern":"{LOOPS}","replacement":"-"}}],"text":"{}"}}"#, letters(40));
    let simulate = |processor: String| format!(r#"{{"pipeline":{{"processors":[{processor}]}},"docs":[{{"_source":{{"s":"{}"}}}}]}}"#, letters(40));
    let evals: String = (0..40).map(|i| format!(r#" | EVAL b{i} = REPLACE(CONCAT(a, \"{i}\"), \"(?=(a+)+b)x\", \"-\")"#)).collect();
    for (uri, body) in [
        ("/_scripts/painless/_execute", script(LONG)),
        // What no statement counts: a number that is raised, a list that holds itself twice, twenty times over and more, …
        ("/_scripts/painless/_execute", script("BigInteger n = BigInteger.valueOf(3); for (int i = 0; i < 40; i++) { n = n.multiply(n); } return n.signum()")),
        ("/_scripts/painless/_execute", script("def l = [1]; for (int i = 0; i < 60; i++) { l = [l, l]; } return l.hashCode()")),
        ("/_scripts/painless/_execute", script("List l = new ArrayList(); for (int i = 0; i < 200000; i++) { l.add(i); } List m = new ArrayList(l); m.add(-1); m.removeAll(l); return m.size()")),
        // and what may not be caught.
        ("/_scripts/painless/_execute", script("while (true) { try { IntStream.range(0, 100000).sum(); } catch (Exception e) { } }")),
        ("/_render/template", format!(r#"{{"source":"{sections}","params":{{"a":[1,2,3,4,5,6,7,8,9,10]}}}}"#)),
        ("/_analyze", analyzer),
        ("/_ingest/pipeline/_simulate", simulate(format!(r#"{{"script":{{"source":"{LONG}"}}}}"#))),
        ("/_ingest/pipeline/_simulate", simulate(format!(r#"{{"gsub":{{"field":"s","pattern":"{LOOPS}","replacement":"-"}}}}"#))),
        ("/_query", format!(r#"{{"query":"ROW a = REPEAT(\"a\", 26){evals} | KEEP b39"}}"#)),
    ] {
        let what = body.chars().take(140).collect::<String>();
        let (status, v) = soon(&c, "POST", uri, body).await;
        assert!(status == 429 && v.contains("search_timeout_exception"), "{uri} {what}: {status} {v:.600}");
    }
    // A short one has all its time again.
    let (status, v) = soon(&c, "POST", "/_scripts/painless/_execute", script("return IntStream.range(0, 1000).sum()")).await;
    assert_eq!((status, v.as_str()), (200, r#"{"result":"499500"}"#));
}

/// How often somebody else is answered until `work` is done: once or twice if they wait for it, some hundred times if not. (How long the
/// slowest takes depends on what else the machine does.)
async fn answers_beside<T>(c: &Arc<Cluster>, work: Vec<tokio::task::JoinHandle<T>>) -> usize {
    let mut answers = 0;
    while !work.iter().all(|w| w.is_finished()) {
        let c = c.clone();
        assert_eq!(tokio::spawn(async move { call(&c, "GET", "/", String::new()).await.0 }).await.unwrap(), 200);
        answers += 1;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    answers
}

/// Others are answered while somebody's request computes, here on the one thread that answers everybody, and nothing computes on for
/// a client that has left.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn nobody_waits_for_what_another_computes() {
    let c = cluster().await;
    call(&c, "PUT", "/_ingest/pipeline/long", format!(r#"{{"processors":[{{"script":{{"source":"{LONG}"}}}}]}}"#)).await;
    for (method, uri, body) in [("POST", "/_scripts/painless/_execute", script(LONG)), ("PUT", "/i/_doc/1?pipeline=long", "{}".to_string())] {
        let other = c.clone();
        let long = tokio::spawn(async move { call(&other, method, uri, body).await });
        let answers = answers_beside(&c, vec![long]).await;
        assert!(answers >= 10, "{uri}: {answers}");
    }
    // Nobody set an end here: only its client's leaving stops it.
    let c = Arc::new(Cluster::open(search_es::ClusterConfig::new("left"), Arc::new(search_es::MemoryStore::new())).await.unwrap());
    let weak = Arc::downgrade(&c);
    let left = tokio::time::timeout(Duration::from_millis(300), call(&c, "POST", "/_scripts/painless/_execute", script(LONG))).await;
    assert!(left.is_err());
    drop(c);
    let began = Instant::now();
    while weak.upgrade().is_some() {
        if began.elapsed() > SOON {
            eprintln!("the script runs on without a client");
            std::process::abort();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Nor for a document that somebody else's keeps waiting, or that is long itself, here with two threads for everybody. No cap: what's
/// asked is who waits, not how long it takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_waits_for_who_waits() {
    let c = Arc::new(Cluster::open(search_es::ClusterConfig::new("waits"), Arc::new(search_es::MemoryStore::new())).await.unwrap());
    let index = format!(
        r#"{{"settings":{{"number_of_shards":1,"index.max_ngram_diff":49,"analysis":{{"char_filter":{{"p":{{"type":"pattern_replace","pattern":"{LOOPS}","replacement":"-"}}}},"tokenizer":{{"n":{{"type":"ngram","min_gram":1,"max_gram":50}}}},"analyzer":{{"a":{{"tokenizer":"keyword","char_filter":["p"]}},"n":{{"tokenizer":"n"}}}}}}}},"mappings":{{"properties":{{"s":{{"type":"text","analyzer":"a"}},"n":{{"type":"text","analyzer":"n"}}}}}}}}"#
    );
    let made = call(&c, "PUT", "/i", index).await;
    assert_eq!(made.0, 200, "{}", made.1);
    let ask = |method: &'static str, uri: String, body: String| {
        let c = c.clone();
        tokio::spawn(async move { call(&c, method, &uri, body).await })
    };
    // A document that takes some seconds, a refresh that waits for it, and documents (and one's reader) that wait for the refresh.
    let began = Instant::now();
    let mut work = vec![ask("PUT", "/i/_doc/long".into(), format!(r#"{{"s":"{}"}}"#, letters(3)))];
    tokio::time::sleep(Duration::from_millis(100)).await;
    work.push(ask("POST", "/i/_refresh".into(), String::new()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    work.extend((0..6).map(|i| ask("PUT", format!("/i/_doc/{i}"), r#"{"s":"short"}"#.into())));
    work.push(ask("GET", "/i/_mget".into(), r#"{"ids":["long"]}"#.into()));
    let answers = answers_beside(&c, work).await;
    println!("behind a long document of {:?}: {answers} answers", began.elapsed());
    assert!(began.elapsed() > Duration::from_millis(500) && answers >= 20, "{:?}, {answers}", began.elapsed());
    // Two texts of 20 KB with a million words each.
    let text: String = (0..20_000).map(|i| char::from(b'a' + (i * i % 23) as u8)).collect();
    let began = Instant::now();
    let answers = answers_beside(&c, (0..2).map(|i| ask("PUT", format!("/i/_doc/n{i}"), format!(r#"{{"n":"{text}"}}"#))).collect()).await;
    println!("beside two long texts of {:?}: {answers} answers", began.elapsed());
    assert!(began.elapsed() > Duration::from_millis(500) && answers >= 20, "{:?}, {answers}", began.elapsed());
}

/// Waiting isn't computing: a short text behind documents that each take all of their time is indexed, however long it waited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_document_has_its_time_after_waiting() {
    let c = cluster().await;
    let index = format!(
        r#"{{"settings":{{"number_of_shards":1,"analysis":{{"char_filter":{{"p":{{"type":"pattern_replace","pattern":"{LOOPS}","replacement":"-"}}}},"analyzer":{{"a":{{"tokenizer":"keyword","char_filter":["p"]}}}}}}}},"mappings":{{"properties":{{"s":{{"type":"text","analyzer":"a"}},"t":{{"type":"text"}}}}}}}}"#
    );
    assert_eq!(call(&c, "PUT", "/i", index).await.0, 200);
    let put = |body: String| {
        let c = c.clone();
        tokio::spawn(async move { call(&c, "PUT", "/i/_doc/1", body).await })
    };
    // One after the other, as they write the same document.
    let long: Vec<_> = (0..3).map(|_| put(format!(r#"{{"s":"{}"}}"#, letters(60)))).collect();
    tokio::time::sleep(CAP / 5).await;
    let began = Instant::now();
    let short: Vec<_> = (0..3).map(|_| put(format!(r#"{{"t":"{}"}}"#, "some words ".repeat(100)))).collect();
    for s in short {
        let (status, v) = s.await.unwrap();
        assert!(status == 201 || status == 200, "{status} {v}");
    }
    println!("waited {:?}", began.elapsed());
    for l in long {
        let (status, v) = l.await.unwrap();
        assert!(status == 400 && v.contains("time_exceeded_exception"), "{status} {v}");
    }
}

/// A write isn't cut off: each document that got done is there, and each one that didn't says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bulk_says_which_documents_ran_out_of_time() {
    let c = cluster().await;
    let pipeline = format!(r#"{{"processors":[{{"script":{{"source":"ctx.seen = true; if (ctx.long == true) {{ {LONG} ctx.n = n }}","ignore_failure":true}}}},{{"set":{{"field":"after","value":1}}}}]}}"#);
    assert_eq!(call(&c, "PUT", "/_ingest/pipeline/p", pipeline).await.0, 200);
    let mut bulk = String::new();
    for i in 0..40 {
        let (pipeline, long) = match i {
            0 => (r#","pipeline":"p""#, false),
            1..30 => (r#","pipeline":"p""#, true),
            _ => ("", false),
        };
        bulk.push_str(&format!("{{\"index\":{{\"_index\":\"i\",\"_id\":\"{i}\"{pipeline}}}}}\n{{\"long\":{long}}}\n"));
    }
    bulk.push_str(&format!("{{\"update\":{{\"_index\":\"i\",\"_id\":\"0\"}}}}\n{{\"script\":{{\"source\":\"{LONG} ctx._source.n = n\"}}}}\n"));
    let (status, v) = soon(&c, "POST", "/_bulk?refresh=true", bulk).await;
    assert_eq!(status, 200, "{v}");
    let v = parse(v.as_bytes()).unwrap().unwrap();
    let Some(Value::Arr(items)) = v.get("items") else { panic!("{}", v.to_json()) };
    for (i, item) in items.iter().enumerate() {
        let item = item.get("index").or(item.get("update")).unwrap();
        // The first that doesn't end took the time of all, those after it may try again.
        let (status, kind) = match i {
            1 => (400, r#""type":"time_exceeded_exception","reason":"computing"#),
            2..30 | 40 => (429, "es_rejected_execution_exception"),
            _ => (201, ""),
        };
        assert_eq!(item.get("status").and_then(Value::as_i64), Some(status), "{i}: {}", item.to_json());
        assert!(item.to_json().contains(kind), "{i}: {}", item.to_json());
    }
    let (_, v) = call(&c, "GET", "/i/_count?filter_path=count", String::new()).await;
    assert_eq!(v, r#"{"count":11}"#);
    // The next request has its own time.
    let (status, v) = soon(&c, "PUT", "/i/_doc/a?pipeline=p", r#"{"long":false}"#.into()).await;
    assert_eq!(status, 201, "{v}");
    let (status, v) = soon(&c, "PUT", "/i/_doc/b?pipeline=p", r#"{"long":true}"#.into()).await;
    assert!(status == 400 && v.contains("time_exceeded_exception"), "{status} {v}");
}

/// An index whose analyzer goes through a text for seconds: the document fails, it isn't indexed with other words.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_that_isnt_analysed_in_time_isnt_indexed() {
    let c = cluster().await;
    let index = format!(
        r#"{{"settings":{{"analysis":{{"char_filter":{{"p":{{"type":"pattern_replace","pattern":"{LOOPS}","replacement":"-"}}}},"analyzer":{{"a":{{"tokenizer":"keyword","char_filter":["p"]}}}}}}}},"mappings":{{"properties":{{"s":{{"type":"text","analyzer":"a"}}}}}}}}"#
    );
    let (status, v) = call(&c, "PUT", "/i", index).await;
    assert_eq!(status, 200, "{v}");
    let (status, v) = soon(&c, "PUT", "/i/_doc/1", format!(r#"{{"s":"{}"}}"#, letters(60))).await;
    assert!(status == 400 && v.contains("time_exceeded_exception"), "{status} {v}");
    // In a bulk that is prepared on several threads, too: the short ones before it are there.
    let bulk: String = (0..200).map(|i| format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n{{\"s\":\"{}\"}}\n", if i == 199 { letters(60) } else { "abc".into() })).collect();
    let (status, v) = soon(&c, "POST", "/i/_bulk?filter_path=items.*.status", bulk).await;
    assert_eq!(status, 200, "{v}");
    assert_eq!((v.matches("201").count(), v.matches("400").count()), (199, 1), "{v}");
}

/// A polygon of many points that takes its time to be cut into triangles: a document with it fails, a search with it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shape_that_isnt_cut_up_in_time_isnt_indexed() {
    let c = cluster().await;
    call(&c, "PUT", "/g", r#"{"mappings":{"properties":{"g":{"type":"geo_shape"}}}}"#.into()).await;
    assert_eq!(call(&c, "PUT", "/g/_doc/a?refresh=true", r#"{"g":{"type":"Point","coordinates":[1,1]}}"#.into()).await.0, 201);
    // A band wound up three hundred times.
    let n = 30_000;
    let at = |i: usize, wide: f64| {
        let (turn, r) = (i as f64 / 100.0 * std::f64::consts::TAU, 5.0 + 70.0 * i as f64 / n as f64 + wide);
        format!("[{:.6},{:.6}]", r * turn.cos(), r * turn.sin())
    };
    let ring: Vec<String> = (0..n).map(|i| at(i, 0.0)).chain((0..n).rev().map(|i| at(i, 0.1))).chain([at(0, 0.0)]).collect();
    let shape = format!(r#"{{"type":"Polygon","coordinates":[[{}]]}}"#, ring.join(","));
    let (status, v) = soon(&c, "PUT", "/g/_doc/1", format!(r#"{{"g":{shape}}}"#)).await;
    assert!(status == 400 && v.contains("time_exceeded_exception"), "{status} {v:.400}");
    let (status, v) = soon(&c, "POST", "/g/_search", format!(r#"{{"query":{{"geo_shape":{{"g":{{"shape":{shape}}}}}}}}}"#)).await;
    assert!(status == 200 || v.contains("search_timeout_exception"), "{status} {v:.400}");
}

/// A query whose text isn't analysed in time has fewer words than it should: its answer says so, and isn't kept for who asks again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_whose_text_isnt_analysed_in_time_says_so() {
    let c = cluster().await;
    let index = format!(
        r#"{{"settings":{{"analysis":{{"char_filter":{{"p":{{"type":"pattern_replace","pattern":"{LOOPS}","replacement":"-"}}}},"analyzer":{{"a":{{"tokenizer":"keyword","char_filter":["p"]}}}}}}}},"mappings":{{"properties":{{"s":{{"type":"text","search_analyzer":"a","analyzer":"standard"}}}}}}}}"#
    );
    assert_eq!(call(&c, "PUT", "/i", index).await.0, 200);
    assert_eq!(call(&c, "PUT", "/i/_doc/1?refresh=true", r#"{"s":"abc"}"#.into()).await.0, 201);
    let query = format!(r#""query":{{"match":{{"s":"{}"}}}}"#, letters(60));
    for body in [format!(r#"{{"size":0,{query}}}"#), format!(r#"{{"timeout":"100ms",{query}}}"#), format!(r#"{{"size":0,"aggs":{{"x":{{"filter":{{"match":{{"s":"{}"}}}}}}}}}}"#, letters(60))] {
        for _ in 0..2 {
            let (status, v) = soon(&c, "POST", "/i/_search", body.clone()).await;
            assert!(status == 200 && v.contains(r#""timed_out":true"#), "{status} {v:.400}");
        }
        let (status, v) = soon(&c, "POST", "/i/_search?allow_partial_search_results=false", body).await;
        assert!(status == 429 && v.contains("search_timeout_exception"), "{status} {v:.400}");
    }
}

/// The cells of a shape that covers the world: as many as there are, the search ends with its time or its memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cells_of_a_shape_end_with_the_search() {
    let c = cluster().await;
    call(&c, "PUT", "/g", r#"{"mappings":{"properties":{"g":{"type":"geo_shape"}}}}"#.into()).await;
    let world = r#"{"g":{"type":"Polygon","coordinates":[[[-179,-84],[179,-84],[179,84],[-179,84],[-179,-84]]]}}"#;
    assert_eq!(call(&c, "PUT", "/g/_doc/1?refresh=true", world.into()).await.0, 201);
    for (grid, precision) in [("geotile_grid", 15), ("geotile_grid", 29), ("geohash_grid", 8), ("geohex_grid", 12)] {
        let (status, v) = soon(&c, "POST", "/g/_search", format!(r#"{{"size":0,"aggs":{{"x":{{"{grid}":{{"field":"g","precision":{precision}}}}}}}}}"#)).await;
        let ended = v.contains(r#""timed_out":true"#) || v.contains("search_timeout_exception") || v.contains("circuit_breaking_exception") || v.contains("array overflow");
        assert!(ended, "{grid} {precision}: {status} {v:.400}");
    }
}
