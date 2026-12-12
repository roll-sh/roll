//! Reindex from remote (`crates/search-es/src/api/remote.rs`) as a migration into roll uses it.
//!
//! Always run, against a hostile mock remote on 127.0.0.1 (plain HTTP): only whitelisted hosts
//! are read; a redirect isn't followed; an oversized page is refused before it's held, also
//! when it comes chunked; a private address is refused without the node's flag, also behind a
//! name that resolves to one (the resolver's check); a third task of one cluster gets a 429;
//! and a remote's answers are never quoted in an error once credentials were sent.
//!
//! Against a real Elasticsearch 9.5.5 over HTTPS (its generated certificate) when
//! `ROLL_REINDEX_ES` names it: a full reindex with a query, API key auth, a wrong password
//! giving Elasticsearch's own error (compared with what Elasticsearch's reindex answers for the
//! same mistake), and a task whose description, status and stored result hold no credential.
//! Start it as:
//!
//! ```sh
//! docker run -d --name roll-reindex-es -m 3g -p 127.0.0.1:39243:9200 -e discovery.type=single-node \
//!   -e ES_JAVA_OPTS='-Xms1g -Xmx1g' -e ELASTIC_PASSWORD=<pw> -e xpack.ml.enabled=false \
//!   -e cluster.routing.allocation.disk.threshold_enabled=false -e indices.merge.disk.check_interval=0 \
//!   -e 'reindex.remote.whitelist=localhost:*' -e reindex.ssl.verification_mode=none \
//!   docker.elastic.co/elasticsearch/elasticsearch:9.5.5
//! docker cp roll-reindex-es:/usr/share/elasticsearch/config/certs/http_ca.crt /tmp/http_ca.crt
//! ROLL_REINDEX_ES=https://127.0.0.1:39243 ROLL_REINDEX_ES_CA=/tmp/http_ca.crt ROLL_REINDEX_ES_PASSWORD=<pw> \
//!   cargo test -p search-es --test reindex_remote
//! ```
//!
//! (The whitelist and `verification_mode` let Elasticsearch reindex from itself for the error
//! comparison.)

use search_es::json::{Value, parse};
use search_es::{Cluster, ClusterConfig, EsRequest, MemoryStore};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn cluster(settings: &[(&str, &str)]) -> Arc<Cluster> {
    let mut cfg = ClusterConfig::new("c");
    for (k, v) in settings {
        cfg.node_settings.push((k.to_string(), v.to_string()));
    }
    let c = Arc::new(Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap());
    c.enable_background_tasks();
    c
}

async fn call(c: &Cluster, method: &str, uri: &str, body: &str) -> (u16, Value, String) {
    let r = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    let resp = search_es::handle(c, r).await;
    let text = String::from_utf8_lossy(&resp.body).into_owned();
    (resp.status, parse(text.as_bytes()).ok().flatten().unwrap_or(Value::Null), text)
}

fn at<'a>(v: &'a Value, path: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    path.split('.')
        .try_fold(v, |v, k| match k.parse::<usize>() {
            Ok(i) => v.as_array().and_then(|a| a.get(i)),
            Err(_) => v.get(k),
        })
        .unwrap_or(&NULL)
}

/// What a mock remote answers a request: status, extra headers, body.
type Answer = (u16, Vec<(String, String)>, String);

/// A remote that answers with `answer(method, path, headers)`; every request is logged.
async fn mock(answer: impl Fn(&str, &str, &[(String, String)]) -> Answer + Send + Sync + 'static) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let (log, answer) = (log.clone(), answer.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let (head_end, len) = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..i]).to_string();
                        let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                        break (i + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or_default().to_string();
                let mut parts = first.split(' ');
                let (method, path) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
                let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
                log.lock().unwrap().push(format!("{method} {path}"));
                let (status, extra, body) = answer(&method, &path, &headers);
                // `transfer-encoding: chunked` in `extra`: the body goes in chunks, no length.
                let chunked = extra.iter().any(|(k, v)| k == "transfer-encoding" && v == "chunked");
                let mut resp = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\nconnection: close\r\n");
                if !chunked {
                    resp.push_str(&format!("content-length: {}\r\n", body.len()));
                }
                for (k, v) in extra {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                let _ = sock.write_all(resp.as_bytes()).await;
                if chunked {
                    for c in body.as_bytes().chunks(8192) {
                        if sock.write_all(format!("{:x}\r\n", c.len()).as_bytes()).await.is_err() || sock.write_all(c).await.is_err() || sock.write_all(b"\r\n").await.is_err() {
                            return;
                        }
                    }
                    let _ = sock.write_all(b"0\r\n\r\n").await;
                } else {
                    let _ = sock.write_all(body.as_bytes()).await;
                }
            });
        }
    });
    (format!("http://{addr}"), seen)
}

fn root() -> String {
    r#"{"name":"n","cluster_name":"remote","version":{"number":"9.5.5"},"tagline":"You Know, for Search"}"#.to_string()
}

fn reindex(host: &str, extra: &str) -> String {
    format!(r#"{{"source":{{"remote":{{"host":"{host}"{extra}}},"index":"src"}},"dest":{{"index":"dst"}}}}"#)
}

/// Settings that let a test cluster read the mock remotes on 127.0.0.1.
const LOCAL: &[(&str, &str)] = &[("roll.reindex.remote.allow_private_hosts", "true"), ("reindex.remote.whitelist", "127.0.0.1:*")];

/// Reindex reads a remote only where the node lets it: only whitelisted hosts (none by default,
/// as Elasticsearch; a node whitelist narrows further, in Elasticsearch's words); no private
/// address without the node's flag, as a literal or behind a name that resolves to one (the
/// resolver's check); no address the node denies (its own endpoints), in any literal form or by
/// name; and no redirect's target. Nothing reaches a refused address.
#[tokio::test]
async fn a_remote_is_read_only_where_the_node_allows() {
    {
        // Elasticsearch's default: nothing is whitelisted, every remote is refused.
        let c = cluster(&[("roll.reindex.remote.allow_private_hosts", "true")]).await;
        let (s, v, _) = call(&c, "POST", "/_reindex", &reindex("https://es.example.com:443", "")).await;
        assert_eq!((s, at(&v, "error.reason").as_str()), (400, Some("[es.example.com:443] not whitelisted in reindex.remote.whitelist")));
    }

    {
        let c = cluster(&[("reindex.remote.whitelist", "*:*")]).await;
        for host in ["http://127.0.0.1:9200", "http://localhost:9200", "https://10.0.0.8:9243", "http://[::1]:9200", "http://169.254.169.254:80"] {
            let (s, v, _) = call(&c, "POST", "/_reindex", &reindex(host, "")).await;
            assert_eq!(s, 400, "{host}: {v:?}");
            let reason = at(&v, "error.reason").as_str().unwrap_or_default();
            assert!(reason.ends_with("is a private address, which reindex from remote may not connect to unless [roll.reindex.remote.allow_private_hosts] is set"), "{reason}");
        }
        // A node whitelist narrows further, in Elasticsearch's words.
        let c = cluster(&[("reindex.remote.whitelist", "search.example.com:443")]).await;
        let (_, v, _) = call(&c, "POST", "/_reindex", &reindex("https://other.example.com:443", "")).await;
        assert_eq!(at(&v, "error.reason").as_str(), Some("[other.example.com:443] not whitelisted in reindex.remote.whitelist"));
    }

    {
        let (remote, seen) = mock(|_, _, _| (200, vec![], root())).await;
        let port = remote.rsplit(':').next().unwrap().to_string();
        let c = cluster(&[("reindex.remote.whitelist", "*:*")]).await;
        let (s, v, text) = call(&c, "POST", "/_reindex", &reindex(&format!("http://localhost.:{port}"), "")).await;
        // `localhost.` is `localhost`: refused as a private address before anything resolves.
        assert_eq!((s, at(&v, "error.type").as_str()), (400, Some("illegal_argument_exception")), "{text}");
        assert!(text.contains("is a private address"), "{text}");
        assert!(seen.lock().unwrap().is_empty(), "a request reached the private address");
    }

    {
        let (target, target_seen) = mock(|_, _, _| (200, vec![], root())).await;
        let (remote, _) = mock(move |_, _, _| (302, vec![("location".into(), format!("{target}/"))], String::new())).await;
        let c = cluster(LOCAL).await;
        let (s, v, _) = call(&c, "POST", "/_reindex", &reindex(&remote, "")).await;
        assert_eq!((s, at(&v, "error.type").as_str()), (302, Some("status_exception")), "{v:?}");
        assert!(at(&v, "error.caused_by.reason").as_str().unwrap_or_default().contains("status line [HTTP/1.1 302 Found]"), "{v:?}");
        assert!(target_seen.lock().unwrap().is_empty(), "the redirect's target was called");
    }

    {
        let (remote, seen) = mock(|_, _, _| (200, vec![], root())).await;
        let port = remote.rsplit(':').next().unwrap().to_string();
        let c = cluster(&[LOCAL, &[("reindex.remote.whitelist", "*:*"), ("roll.reindex.remote.deny_addresses", "127.0.0.0/8,::1")]].concat()).await;
        for host in [format!("http://127.0.0.1:{port}"), format!("http://127.000.000.001:{port}"), format!("http://[::ffff:127.0.0.1]:{port}")] {
            let (s, v, text) = call(&c, "POST", "/_reindex", &reindex(&host, "")).await;
            assert!(s >= 400, "{host}: {text}");
            let _ = v;
        }
        let (s, v, text) = call(&c, "POST", "/_reindex", &reindex(&format!("http://localhost.:{port}"), "")).await;
        assert_eq!((s, at(&v, "error.type").as_str()), (500, Some("connect_exception")), "{text}");
        assert!(text.contains("an address roll may not reach"), "{text}");
        assert!(seen.lock().unwrap().is_empty(), "a request reached a denied address");
    }
}

/// A remote's page is bounded before roll builds anything from it: one over the buffer limit is
/// refused before it's held, also when it comes chunked (no `Content-Length` to refuse up
/// front); its cost is charged to the node's budget (two million zeros under a small budget fail
/// as Elasticsearch's breaker does); one with more hits than roll asked for (`size`) is refused
/// while it's read. Nothing is written or left held, and the point in time is released.
#[tokio::test]
async fn a_remotes_page_is_bounded_before_it_is_built() {
    {
        oversized(false).await;
        // No `Content-Length` to refuse up front: the cap holds while the body streams in.
        oversized(true).await;
    }

    {
        let zeros = format!(r#"{{"pit_id":"p","hits":{{"total":{{"value":1,"relation":"eq"}},"hits":[{{"_index":"src","_id":"1","_source":{{"z":[{}0]}},"sort":[1]}}]}}}}"#, "0,".repeat(2_000_000));
        let (remote, _) = mock(move |m, p, _| match (m, p) {
            ("GET", "/") => (200, vec![], root()),
            (_, p) if p.contains("_pit") => (200, vec![], r#"{"id":"p"}"#.into()),
            _ => (200, vec![], zeros.clone()),
        })
        .await;
        let c = cluster(&[LOCAL, &[("roll.reindex.remote.memory", "1mb")]].concat()).await;
        let (s, v, text) = call(&c, "POST", "/_reindex", &reindex(&remote, "")).await;
        assert_eq!((s, at(&v, "error.type").as_str()), (429, Some("circuit_breaking_exception")), "{text}");
        assert_eq!(c.remote.budget.used(), 0);
    }

    {
        let hit = |i: u32| format!(r#"{{"_index":"src","_id":"{i}","_source":{{"n":{i}}},"sort":[{i}]}}"#);
        let page = format!(r#"{{"pit_id":"p","hits":{{"total":{{"value":3,"relation":"eq"}},"hits":[{},{},{}]}}}}"#, hit(1), hit(2), hit(3));
        let (remote, _) = mock(move |m, p, _| match (m, p) {
            ("GET", "/") => (200, vec![], root()),
            (_, p) if p.contains("_pit") => (200, vec![], r#"{"id":"p"}"#.into()),
            _ => (200, vec![], page.clone()),
        })
        .await;
        let c = cluster(LOCAL).await;
        let body = format!(r#"{{"source":{{"remote":{{"host":"{remote}"}},"index":"src","size":2}},"dest":{{"index":"dst"}}}}"#);
        let (s, v, text) = call(&c, "POST", "/_reindex", &body).await;
        assert_eq!(s, 500, "{text}");
        assert!(text.contains("the remote answered with more hits than the [2] roll asked for"), "{text}");
        let (_, n, _) = call(&c, "GET", "/dst/_count", "").await;
        assert_eq!(at(&n, "count").as_i64().unwrap_or(0), 0, "nothing written: {v:?}");
        assert_eq!(c.remote.budget.used(), 0);
    }
}

async fn oversized(chunked: bool) {
    let big = format!(r#"{{"pit_id":"p","hits":{{"total":{{"value":1,"relation":"eq"}},"hits":[{{"_index":"src","_id":"1","_source":{{"x":"{}"}},"sort":[1]}}]}}}}"#, "a".repeat(200_000));
    let (remote, seen) = mock(move |m, p, _| match (m, p) {
        ("GET", "/") => (200, vec![], root()),
        (_, p) if p.contains("_pit") => (200, vec![], r#"{"id":"p"}"#.into()),
        _ => (200, if chunked { vec![("transfer-encoding".into(), "chunked".into())] } else { vec![] }, big.clone()),
    })
    .await;
    let c = cluster(&[LOCAL, &[("roll.reindex.remote.buffer_limit", "64kb")]].concat()).await;
    let (s, v, _) = call(&c, "POST", "/_reindex", &reindex(&remote, "")).await;
    assert_eq!(s, 400, "{v:?}");
    assert_eq!(at(&v, "error.reason").as_str(), Some("Remote responded with a chunk that was too large. Use a smaller batch size."));
    let cause = at(&v, "error.caused_by.reason").as_str().unwrap_or_default().to_string();
    assert!(cause.ends_with("for the configured buffer limit [65536]"), "{v:?}");
    if chunked {
        // Refused as soon as it passed the cap, not once all 200 kB were in.
        let n: u64 = cause.split('[').nth(1).and_then(|x| x.split(']').next()).and_then(|x| x.parse().ok()).unwrap_or(u64::MAX);
        assert!(n <= 65536 + 8192, "{cause}");
    }
    assert_eq!(c.remote.budget.used(), 0, "the node's budget holds nothing once the page is refused");
    let (_, idx, _) = call(&c, "GET", "/dst/_count", "").await;
    assert_eq!(at(&idx, "count").as_i64().unwrap_or(0), 0, "nothing written: {idx:?}");
    // The point in time is released however the run ends.
    assert!(seen.lock().unwrap().iter().any(|r| r == "DELETE /_pit"), "{:?}", seen.lock().unwrap());
}

/// A remote that echoes whatever credentials it got into its errors, also in forms no scrub
/// would know (percent-encoded, JSON-escaped).
#[tokio::test]
async fn echoed_credentials_never_reach_an_error_or_a_task() {
    let (remote, _) = mock(|_, _, headers| {
        let auth = headers.iter().find(|(k, _)| k == "authorization").map(|(_, v)| v.clone()).unwrap_or_default();
        (401, vec![], format!(r#"{{"error":"bad credentials [{auth}] [hunter2%2Dsecret] [hunter2\u002dsecret] [c2VjcmV0LWtleS12YWx1ZQ%3D%3D]"}}"#))
    })
    .await;
    let c = cluster(LOCAL).await;
    // Each request's own credentials: the password and its Basic token, or the API key.
    for (creds, secrets) in [
        (r#","username":"elastic","password":"hunter2-secret""#, &["hunter2", "ZWxhc3RpYzpo"][..]),
        (r#","headers":{"Authorization":"ApiKey c2VjcmV0LWtleS12YWx1ZQ=="}"#, &["c2VjcmV0"][..]),
    ] {
        let leaked = |text: &str| secrets.iter().any(|s| text.contains(s));
        let (s, v, text) = call(&c, "POST", "/_reindex", &reindex(&remote, creds)).await;
        assert_eq!((s, at(&v, "error.type").as_str()), (401, Some("status_exception")), "{text}");
        assert!(!leaked(&text), "{text}");
        assert!(text.contains("the remote's answer isn't shown: the request carried credentials"), "{text}");
        // The same as a task: its stored result, its description and the task list.
        let (s, v, _) = call(&c, "POST", "/_reindex?wait_for_completion=false", &reindex(&remote, creds)).await;
        assert_eq!(s, 200, "{v:?}");
        let task = at(&v, "task").as_str().unwrap().to_string();
        let (_, done, text) = call(&c, "GET", &format!("/_tasks/{task}?wait_for_completion=true&timeout=10s"), "").await;
        assert_eq!(at(&done, "completed").as_bool(), Some(true), "{text}");
        assert_eq!(at(&done, "task.description").as_str().map(|d| d.starts_with("reindex from [host=127.0.0.1 port=")), Some(true), "{text}");
        assert!(!leaked(&text), "{text}");
    }
}

/// Two tasks run at once on a cluster; a third gets a 429 until one ends.
#[tokio::test]
async fn a_third_concurrent_task_is_refused() {
    let page = r#"{"pit_id":"p","hits":{"total":{"value":3,"relation":"eq"},"hits":[{"_index":"src","_id":"1","_source":{"n":1},"sort":[1]}]}}"#;
    let (remote, _) = mock(move |m, p, _| match (m, p) {
        ("GET", "/") => (200, vec![], root()),
        (_, p) if p.contains("_pit") => (200, vec![], r#"{"id":"p","succeeded":true}"#.into()),
        _ => (200, vec![], page.to_string()),
    })
    .await;
    let c = cluster(LOCAL).await;
    // Almost unthrottled never: each waits after its first page.
    let start = |dest: &str| reindex(&remote, "").replace(r#""index":"dst""#, &format!(r#""index":"{dest}""#));
    let mut tasks = Vec::new();
    for dest in ["a", "b"] {
        let (s, v, text) = call(&c, "POST", "/_reindex?wait_for_completion=false&requests_per_second=0.0001", &start(dest)).await;
        assert_eq!(s, 200, "{text}");
        tasks.push(at(&v, "task").as_str().unwrap().to_string());
    }
    let (s, v, text) = call(&c, "POST", "/_reindex?wait_for_completion=false&requests_per_second=0.0001", &start("c")).await;
    assert_eq!((s, at(&v, "error.type").as_str()), (429, Some("es_rejected_execution_exception")), "{text}");
    // A cancel gives the place back.
    call(&c, "POST", &format!("/_tasks/{}/_cancel", tasks[0]), "").await;
    let (_, done, text) = call(&c, "GET", &format!("/_tasks/{}?wait_for_completion=true&timeout=10s", tasks[0]), "").await;
    assert_eq!(at(&done, "response.canceled").as_str(), Some("by user request"), "{text}");
    let (s, v, text) = call(&c, "POST", "/_reindex?wait_for_completion=false&requests_per_second=0.0001", &start("c")).await;
    assert_eq!(s, 200, "{text}");
    for t in [&tasks[1], &at(&v, "task").as_str().unwrap().to_string()] {
        call(&c, "POST", &format!("/_tasks/{t}/_cancel"), "").await;
        call(&c, "GET", &format!("/_tasks/{t}?wait_for_completion=true&timeout=10s"), "").await;
    }
    assert_eq!(c.remote.tasks.held(&c.name), 0);
}

/// The node's slots of a request, as a log: `give` and `take` in the order the request moved
/// them.
struct LoggedSlots(Arc<Mutex<Vec<String>>>);

impl search_es::thread_pool::NodeSlots for LoggedSlots {
    fn give_back(&self) {
        self.0.lock().unwrap().push("give".into());
    }

    fn take_back(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move { self.0.lock().unwrap().push("take".into()) })
    }
}

/// A foreground reindex cancelled while it waits for a remote's page (which never comes):
/// the page's wait gave the request's slots back, and they're taken back as soon as the run
/// stops, before it goes on (closing the remote's point in time, storing the result), not left
/// out until some later wait.
#[tokio::test]
async fn a_reindex_cancelled_mid_page_takes_its_slots_back_before_it_goes_on() {
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote = format!("http://{}", listener.local_addr().unwrap());
    let seen = log.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 65536];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = head.lines().next().unwrap_or_default().to_string();
                let mut parts = line.split(' ');
                let (method, path) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
                seen.lock().unwrap().push(format!("{method} {path}"));
                let body = match (method.as_str(), path.as_str()) {
                    ("GET", "/") => root(),
                    (_, p) if p.contains("_pit") => r#"{"id":"p","succeeded":true}"#.into(),
                    // A page that never comes.
                    _ => return std::future::pending::<()>().await,
                };
                let _ = sock.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    let c = cluster(LOCAL).await;
    let slots: Arc<dyn search_es::thread_pool::NodeSlots> = Arc::new(LoggedSlots(log.clone()));
    let (c2, body) = (c.clone(), reindex(&remote, ""));
    let run = tokio::spawn(async move { search_es::rest::handle_admitted(&c2, EsRequest::json("POST", "/_reindex", body), None, Some(slots)).await });
    let page = || log.lock().unwrap().iter().position(|e| e.contains("_search"));
    let out = || {
        let l = log.lock().unwrap();
        l.iter().filter(|e| *e == "give").count() > l.iter().filter(|e| *e == "take").count()
    };
    for _ in 0..1000 {
        if page().is_some() && out() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(page().is_some() && out(), "the page's wait never gave the slots back: {:?}", log.lock().unwrap());
    let asked = page().unwrap();
    let (s, _, text) = call(&c, "POST", "/_tasks/_cancel?actions=*reindex", "").await;
    assert_eq!(s, 200, "{text}");
    let resp = tokio::time::timeout(std::time::Duration::from_secs(10), run).await.expect("the cancelled reindex answers").unwrap();
    let text = String::from_utf8_lossy(&resp.body).into_owned();
    let v = parse(text.as_bytes()).ok().flatten().unwrap_or(Value::Null);
    assert_eq!((resp.status, at(&v, "canceled").as_str()), (200, Some("by user request")), "{text}");
    let log = log.lock().unwrap().clone();
    let after_page = &log[asked..];
    let take = after_page.iter().position(|e| e == "take").unwrap_or_else(|| panic!("never taken back: {log:?}"));
    let close = after_page.iter().position(|e| e.starts_with("DELETE") && e.contains("_pit")).unwrap_or(usize::MAX);
    assert!(take < close, "the run went on to close the remote's point in time holding no slot: {log:?}");
    assert_eq!(log.iter().filter(|e| *e == "give").count(), log.iter().filter(|e| *e == "take").count(), "{log:?}");
}

// --- a real Elasticsearch 9.5.5 over HTTPS -----------------------------------------------------

struct Es {
    url: String,
    ca: String,
    password: String,
    http: reqwest::Client,
}

fn real_es() -> Option<Es> {
    let url = std::env::var("ROLL_REINDEX_ES").ok()?;
    let ca = std::env::var("ROLL_REINDEX_ES_CA").expect("ROLL_REINDEX_ES_CA: the remote's CA certificate");
    let password = std::env::var("ROLL_REINDEX_ES_PASSWORD").expect("ROLL_REINDEX_ES_PASSWORD: elastic's password");
    let pem = std::fs::read(&ca).unwrap();
    let http = reqwest::Client::builder().tls_certs_merge(reqwest::Certificate::from_pem_bundle(&pem).unwrap()).build().unwrap();
    Some(Es { url, ca, password, http })
}

impl Es {
    async fn call(&self, method: reqwest::Method, path: &str, body: Option<&str>) -> (u16, Value) {
        let mut r = self.http.request(method, format!("{}{path}", self.url)).basic_auth("elastic", Some(&self.password));
        if let Some(b) = body {
            r = r.header("content-type", "application/json").body(b.to_string());
        }
        let resp = r.send().await.unwrap();
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.unwrap();
        (status, parse(&bytes).ok().flatten().unwrap_or(Value::Null))
    }
}

/// `v` with `from` replaced by `to` wherever a string holds it.
fn replace(v: &Value, from: &str, to: &str) -> Value {
    parse(v.to_json().replace(from, to).as_bytes()).unwrap().unwrap()
}

#[tokio::test]
async fn from_a_real_elasticsearch_over_https() {
    let Some(es) = real_es() else {
        eprintln!("skipped: set ROLL_REINDEX_ES (see the module docs)");
        return;
    };
    use reqwest::Method;
    let _ = es.call(Method::DELETE, "/roll-src", None).await;
    let (s, v) = es.call(Method::PUT, "/roll-src", Some(r#"{"settings":{"number_of_shards":2},"mappings":{"properties":{"n":{"type":"integer"},"tag":{"type":"keyword"}}}}"#)).await;
    assert_eq!(s, 200, "{v:?}");
    let mut bulk = String::new();
    for i in 0..250 {
        bulk.push_str(&format!("{{\"index\":{{\"_id\":\"{i}\"{}}}}}\n{{\"n\":{i},\"tag\":\"{}\"}}\n", if i % 50 == 0 { ",\"routing\":\"r\"" } else { "" }, if i % 2 == 0 { "even" } else { "odd" }));
    }
    let resp = es.http.post(format!("{}/roll-src/_bulk?refresh=true", es.url)).basic_auth("elastic", Some(&es.password)).header("content-type", "application/x-ndjson").body(bulk).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let (_, key) = es.call(Method::POST, "/_security/api_key", Some(r#"{"name":"roll-migrate","role_descriptors":{"r":{"cluster":["monitor"],"indices":[{"names":["roll-src"],"privileges":["read","view_index_metadata"]}]}}}"#)).await;
    let api_key = at(&key, "encoded").as_str().unwrap().to_string();

    let c = cluster(&[LOCAL, &[("reindex.ssl.certificate_authorities", es.ca.as_str())]].concat()).await;
    let remote = |creds: &str, index: &str, dest: &str, extra: &str| format!(r#"{{"source":{{"remote":{{"host":"{}"{creds}}},"index":"{index}","size":40{extra}}},"dest":{{"index":"{dest}"}}}}"#, es.url);
    let basic = format!(r#","username":"elastic","password":"{}""#, es.password);

    // A full copy with a query, page by page; routing kept.
    let (s, v, text) = call(&c, "POST", "/_reindex?refresh=true", &remote(&basic, "roll-src", "evens", r#","query":{"term":{"tag":"even"}}"#)).await;
    assert_eq!((s, at(&v, "created").as_i64(), at(&v, "total").as_i64(), at(&v, "batches").as_i64()), (200, Some(125), Some(125), Some(4)), "{text}");
    let (_, d, _) = call(&c, "GET", "/evens/_doc/50?routing=r", "").await;
    assert_eq!(at(&d, "_source.n").as_i64(), Some(50), "{d:?}");

    // An API key in `headers`.
    let (s, v, text) = call(&c, "POST", "/_reindex?refresh=true", &remote(&format!(r#","headers":{{"Authorization":"ApiKey {api_key}"}}"#), "roll-src", "all", "")).await;
    assert_eq!((s, at(&v, "created").as_i64()), (200, Some(250)), "{text}");
    assert!(!text.contains(&api_key));

    // A wrong password: Elasticsearch's own answer for the same mistake (its reindex from itself),
    // the hosts aside, and without the remote's body (the request carried credentials).
    let wrong = r#","username":"elastic","password":"wrong-password-1""#;
    let (s, mine, text) = call(&c, "POST", "/_reindex", &remote(wrong, "roll-src", "x", "")).await;
    assert!(!text.contains("wrong-password-1"), "{text}");
    let (es_status, theirs) = es.call(Method::POST, "/_reindex", Some(&remote(wrong, "roll-src", "x", "").replace(&es.url, "https://localhost:9200"))).await;
    assert_eq!((s, at(&mine, "error.type").as_str()), (401, Some("status_exception")), "{text}");
    assert_eq!(s, es_status);
    let (mine, theirs) = (replace(&mine, &es.url, "HOST"), replace(&theirs, "https://localhost:9200", "HOST"));
    let shape = |v: &Value| {
        let first_line = |p: &str| at(v, p).as_str().unwrap_or_default().lines().next().unwrap_or_default().to_string();
        (at(v, "status").as_i64(), at(v, "error.type").to_json(), at(v, "error.root_cause.0.type").to_json(), at(v, "error.caused_by.type").to_json(), first_line("error.caused_by.reason"))
    };
    assert_eq!(shape(&mine), shape(&theirs));
    assert!(at(&theirs, "error.reason").as_str().unwrap_or_default().starts_with("body={"), "{theirs:?}");

    // A task: its description, status and stored result never hold a credential; cancel stops it.
    let (_, v, _) = call(&c, "POST", "/_reindex?wait_for_completion=false&requests_per_second=1", &remote(&basic, "roll-src", "slow", "")).await;
    let task = at(&v, "task").as_str().unwrap().to_string();
    let mut listed = String::new();
    for _ in 0..50 {
        let (_, l, text) = call(&c, "GET", "/_tasks?detailed=true&actions=*reindex", "").await;
        listed = text;
        if l.to_json().contains("\"created\":40") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let port = es.url.rsplit(':').next().unwrap();
    assert!(listed.contains(&format!("reindex from [scheme=https host=127.0.0.1 port={port}][roll-src] to [slow]")), "{listed}");
    call(&c, "POST", &format!("/_tasks/{task}/_cancel"), "").await;
    let (_, done, text) = call(&c, "GET", &format!("/_tasks/{task}?wait_for_completion=true&timeout=10s"), "").await;
    assert_eq!((at(&done, "completed").as_bool(), at(&done, "response.canceled").as_str()), (Some(true), Some("by user request")), "{text}");
    for t in [&listed, &text] {
        assert!(!t.contains(&es.password) && !t.contains("ZWxhc3RpYz"), "{t}");
    }
    let (_, open) = es.call(Method::GET, "/_nodes/stats/indices/search", None).await;
    let contexts: i64 = open.get("nodes").and_then(Value::as_object).map(|n| n.values().filter_map(|x| at(x, "indices.search.open_contexts").as_i64()).sum()).unwrap_or(0);
    assert_eq!(contexts, 0, "every point in time released: {open:?}");
    let _ = es.call(Method::DELETE, "/roll-src", None).await;
}
