//! A roll stream's topic into a cluster's index (`roll_stream`, docs/search/guides/roll-streams.md):
//! a real stream broker in process, read through its own records route as rolld wires it
//! (`search_control::streams::Routed`), with roll-access's answers faked per maker and stream.

use super::*;
use std::collections::HashSet;
use std::sync::Mutex;

struct Streams {
    broker: Arc<stream_broker::Broker>,
    router: axum::Router,
    /// Who roll-access lets read which stream here: (maker, stream id). The operator reads all; a
    /// token links as `tok_t` and reads as `operator-token:tok_t`.
    readers: Arc<Mutex<HashSet<(String, String)>>>,
    /// Added to every partition's end in the offsets the connector's side reads: ends a read from
    /// the cursor never reaches (a topic made again, records retention dropped).
    phantom: Arc<std::sync::atomic::AtomicI64>,
}

impl Streams {
    fn allow(&self, maker: &str, stream: &str) {
        self.readers.lock().unwrap().insert((maker.to_string(), stream.to_string()));
    }
}

async fn streams(e: &Env) -> Streams {
    // Under the env's home, which goes with it.
    let dir = e.home.join("streams");
    std::fs::create_dir_all(&dir).unwrap();
    let broker = stream_broker::Broker::new(stream_broker::Config::local(dir.clone())).await.unwrap();
    // Its background work: group-committed fsyncs (acknowledged writes), uploads.
    tokio::spawn(broker.clone().run());
    let router = stream_broker::http::router(broker.clone());
    let phantom: Arc<std::sync::atomic::AtomicI64> = Arc::default();
    let by = phantom.clone();
    let inflated = router.clone().layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
        let by = by.load(std::sync::atomic::Ordering::SeqCst);
        async move {
            let offsets = req.uri().path().ends_with("/offsets");
            let resp = next.run(req).await;
            if !offsets || by == 0 {
                return resp;
            }
            use http_body_util::BodyExt;
            let (mut parts, body) = resp.into_parts();
            let mut v: Value = serde_json::from_slice(&body.collect().await.unwrap().to_bytes()).unwrap();
            for p in v["partitions"].as_array_mut().into_iter().flatten() {
                p["end_offset"] = json!(p["end_offset"].as_i64().unwrap() + by);
            }
            parts.headers.remove(axum::http::header::CONTENT_LENGTH);
            axum::response::Response::from_parts(parts, axum::body::Body::from(v.to_string()))
        }
    }));
    let routes = Arc::new(std::sync::OnceLock::new());
    let _ = routes.set(inflated);
    let readers: Arc<Mutex<HashSet<(String, String)>>> = Arc::default();
    let (b, r, l) = (broker.clone(), readers.clone(), readers.clone());
    let reads = move |set: &Mutex<HashSet<(String, String)>>, maker: &str, stream: &str| maker == "operator" || set.lock().unwrap().contains(&(maker.to_string(), stream.to_string()));
    e.control.set_streams(Arc::new(search_control::streams::Routed {
        routes,
        resolve: Arc::new(move |s: &str, t: &str| {
            b.find_stream(s).filter(|x| x.topic(t).is_some()).map(|x| x.id.clone()).ok_or_else(|| search_control::streams::Failure::Refused(format!("no topic {t} in {s}")))
        }),
        reaches: Arc::new(move |maker: &str, stream: &str| reads(&r, maker, stream)),
        // The gate's decision on `GET /v1/streams/{id}/topics/{t}/records` for the acting token.
        may_link: Arc::new(move |acting: String, _agent: bool, path: String| {
            let stream = path.strip_prefix("/v1/streams/").and_then(|p| p.split('/').next()).unwrap_or_default().to_string();
            let ok = reads(&l, &format!("operator-token:{acting}"), &stream);
            Box::pin(async move { ok })
        }),
    }));
    Streams { broker, router, readers, phantom }
}

impl Streams {
    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let req = axum::http::Request::builder().method(method).uri(path).header("content-type", "application/json").body(axum::body::Body::from(body.to_string())).unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn produce(&self, stream: &str, records: Value) {
        let (s, v) = self.call("POST", &format!("/v1/streams/{stream}/topics/orders/records"), json!({ "records": records })).await;
        assert!(s < 300, "{s} {v}");
    }
}

impl Env {
    async fn console(&self, cluster: &str, method: &str, path: &str, body: Option<Value>) -> Value {
        let mut b = json!({ "method": method, "path": path });
        if let Some(x) = body {
            b["body"] = x;
        }
        body_of(&self.post(&format!("/v1/search/clusters/{cluster}/request"), b).await)
    }

    /// Waits for connector `cid`'s newest job to end; the job.
    async fn job_done(&self, cluster: &str, cid: &str) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let jobs = self.console(cluster, "GET", &format!("/_connector/_sync_job?connector_id={cid}"), None).await;
            let busy = jobs["results"].as_array().into_iter().flatten().any(|j| matches!(j["status"].as_str(), Some("pending" | "in_progress" | "suspended")));
            if !busy {
                return jobs["results"][0].clone();
            }
            assert!(std::time::Instant::now() < deadline, "{jobs}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn count(&self, cluster: &str, index: &str) -> i64 {
        self.console(cluster, "POST", &format!("/{index}/_refresh"), None).await;
        self.console(cluster, "GET", &format!("/{index}/_count"), None).await["count"].as_i64().unwrap_or(-1)
    }
}

fn body_of(r: &Value) -> Value {
    serde_json::from_str(r["body"].as_str().unwrap_or("null")).unwrap_or(Value::Null)
}

/// A topic's records become documents, its poison goes to the dead letter, a later sync after the
/// cluster unloaded reads only what's new (no duplicates), and linking needs read on the stream.
#[tokio::test(flavor = "multi_thread")]
async fn a_roll_stream_topic_lands_in_an_index() {
    let e = env().await;
    let s = streams(&e).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "pipe" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (st, _key, _secret) = s.broker.create_stream("shop", Default::default()).unwrap();
    let sid = st.id.clone();
    let (code, v) = s.call("POST", &format!("/v1/streams/{sid}/topics"), json!({ "name": "orders", "partitions": 2 })).await;
    assert!(code < 300, "{code} {v}");
    s.produce(&sid, json!([
        { "key": "o-1", "value": { "item": "tea", "qty": 2 } },
        { "key": "o-2", "value": { "item": "cake", "qty": 1 } },
        { "key": "o-3", "value": "not json at all" },
        { "key": "o-4", "value": { "item": "jam", "qty": 3 } },
    ]))
    .await;
    let link = json!({ "stream": "shop", "topic": "orders", "id": "orders-feed" });
    let path = format!("/v1/search/clusters/{id}/connectors/roll-stream");

    // A token with write on the cluster that reads another tenant's stream, not this one:
    // refused, nothing made; and a stream or topic that doesn't exist answers the same.
    let (other, _, _) = s.broker.create_stream("elsewhere", Default::default()).unwrap();
    s.allow("operator-token:tok_t", &other.id);
    let token = json!([{ "product": "search", "resources": [{ "id": id }], "actions": { "write": "allow", "read": "allow" } }]).to_string();
    let as_token = |body: &Value| e.http.post(format!("{}{path}", e.api)).header("x-test-grant", token.as_str()).json(body).send();
    let refused: Vec<(u16, String)> = futures::future::join_all(
        [link.clone(), json!({ "stream": "shop", "topic": "nope", "id": "orders-feed" }), json!({ "stream": "nope", "topic": "orders", "id": "orders-feed" })]
            .iter()
            .map(|b| async move {
                let r = as_token(b).await.unwrap();
                (r.status().as_u16(), r.text().await.unwrap())
            }),
    )
    .await;
    for (code, text) in &refused {
        assert_eq!(*code, 403, "{text}");
        assert!(text.contains("has no topic") && text.contains("you may read"), "{text}");
    }
    // An index without Elastic's `content-` prefix for managed connectors: refused as Elasticsearch does.
    let (code, v) = e.call(reqwest::Method::POST, &path, Some(json!({ "stream": "shop", "topic": "orders", "index_name": "orders", "id": "orders-feed" }))).await;
    assert!(code == 400 && v.to_string().contains("content-"), "{code} {v}");
    let none = e.console(&id, "GET", "/_connector/orders-feed", None).await;
    assert_eq!(none["error"]["type"], "resource_not_found_exception", "{none}");
    // A connector made through the cluster's own endpoint, naming the stream: it never reads it.
    e.console(&id, "PUT", "/_connector/sneaky", Some(json!({ "index_name": "content-sneaky", "service_type": "roll_stream", "is_native": true }))).await;
    e.console(&id, "PUT", "/_connector/sneaky/_configuration", Some(json!({ "values": { "stream": sid, "topic": "orders" } }))).await;
    e.console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "sneaky" }))).await;
    let j = e.job_done(&id, "sneaky").await;
    assert_eq!(j["status"], "error", "{j}");
    assert!(j["error"].as_str().unwrap().contains("linked through roll's API"), "{j}");

    // Linked by a token roll-access lets read the stream: the topic lands.
    s.allow("operator-token:tok_t", &sid);
    let r = as_token(&link).await.unwrap();
    assert_eq!(r.status().as_u16(), 201, "{}", r.text().await.unwrap());
    let j = e.job_done(&id, "orders-feed").await;
    assert_eq!(j["status"], "completed", "{j}");
    assert_eq!((j["indexed_document_count"].as_i64(), j["metadata"]["dead_lettered_count"].as_i64()), (Some(3), Some(1)), "{j}");
    assert_eq!(e.count(&id, "content-orders").await, 3);
    // Ids are partition-offset: the poison's offset is the one missing.
    let doc = e.console(&id, "GET", "/content-orders/_search", Some(json!({ "query": { "term": { "item.keyword": "jam" } } }))).await;
    assert_eq!(doc["hits"]["hits"][0]["_source"]["qty"], 3, "{doc}");
    assert_eq!(e.count(&id, "content-orders-dead-letter").await, 1);
    let dead = e.console(&id, "GET", "/content-orders-dead-letter/_search", None).await;
    let d = &dead["hits"]["hits"][0]["_source"];
    assert_eq!((d["key"].as_str(), d["value"].as_str(), d["topic"].as_str()), (Some("o-3"), Some("not json at all"), Some("orders")), "{dead}");
    assert!(d["error"].as_str().is_some_and(|e| !e.is_empty()), "{dead}");

    // The cluster unloads (a restart, a takeover); two more records; the next sync reads only them.
    assert!(e.control.node.unload("pipe").await);
    s.produce(&sid, json!([{ "key": "o-5", "value": { "item": "bread", "qty": 1 } }, { "key": "o-6", "value": { "item": "milk", "qty": 2 } }])).await;
    e.console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "orders-feed", "job_type": "incremental" }))).await;
    let j = e.job_done(&id, "orders-feed").await;
    assert_eq!((j["status"].as_str(), j["indexed_document_count"].as_i64(), j["metadata"]["dead_lettered_count"].as_i64()), (Some("completed"), Some(2), None), "{j}");
    assert_eq!(e.count(&id, "content-orders").await, 5);
    // Nothing new: the job leaves no record, and the count stays.
    let before = e.console(&id, "GET", "/_connector/_sync_job?connector_id=orders-feed", None).await["count"].as_i64();
    e.console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "orders-feed" }))).await;
    e.job_done(&id, "orders-feed").await;
    assert_eq!(e.console(&id, "GET", "/_connector/_sync_job?connector_id=orders-feed", None).await["count"].as_i64(), before);
    assert_eq!(e.count(&id, "content-orders").await, 5);

    // The maker loses read on the stream: the next page is refused, and nothing more lands.
    s.readers.lock().unwrap().clear();
    s.produce(&sid, json!([{ "key": "o-7", "value": { "item": "salt", "qty": 1 } }])).await;
    e.console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "orders-feed" }))).await;
    let j = e.job_done(&id, "orders-feed").await;
    assert_eq!(j["status"], "error", "{j}");
    assert!(j["error"].as_str().unwrap().contains("may no longer read"), "{j}");
    assert_eq!(e.count(&id, "content-orders").await, 5);
}

/// A client's console request carrying the link header (naming a stream it has no rights on, as
/// the operator) makes a connector that never reads: `call_any` drops the header.
#[tokio::test(flavor = "multi_thread")]
async fn a_console_request_cannot_forge_the_link() {
    let e = env().await;
    let s = streams(&e).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "forge" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (st, _key, _secret) = s.broker.create_stream("victim", Default::default()).unwrap();
    let sid = st.id.clone();
    let (code, v) = s.call("POST", &format!("/v1/streams/{sid}/topics"), json!({ "name": "orders", "partitions": 1 })).await;
    assert!(code < 300, "{code} {v}");
    s.produce(&sid, json!([{ "key": "k", "value": { "secret": "of another tenant" } }])).await;
    let link = json!({ "maker": "operator", "stream": sid, "topic": "orders" }).to_string();
    let put = json!({
        "method": "PUT", "path": "/_connector/forged",
        "body": { "index_name": "content-forged", "service_type": "roll_stream", "is_native": true },
        "headers": [["X-Roll-Stream-Link", link]],
    });
    e.post(&format!("/v1/search/clusters/{id}/request"), put).await;
    e.console(&id, "PUT", "/_connector/forged/_configuration", Some(json!({ "values": { "stream": sid, "topic": "orders" } }))).await;
    e.console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "forged" }))).await;
    let j = e.job_done(&id, "forged").await;
    assert_eq!(j["status"], "error", "{j}");
    assert!(j["error"].as_str().unwrap_or_default().contains("linked through roll's API"), "{j}");
}

/// `id_from: key` with keys that aren't UTF-8: two different keys never become one `_id` (read as
/// text they'd both be U+FFFD); a key that isn't text goes to the dead letter.
#[tokio::test(flavor = "multi_thread")]
async fn binary_keys_never_share_a_document() {
    let e = env().await;
    let s = streams(&e).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "binkeys" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (st, _key, _secret) = s.broker.create_stream("bin", Default::default()).unwrap();
    let sid = st.id.clone();
    let (code, v) = s.call("POST", &format!("/v1/streams/{sid}/topics"), json!({ "name": "orders", "partitions": 1 })).await;
    assert!(code < 300, "{code} {v}");
    // 0xff and 0xfe: both read as "\u{fffd}" by encoding=text.
    s.produce(&sid, json!([{ "key_base64": "/w==", "value": { "n": 1 } }, { "key_base64": "/g==", "value": { "n": 2 } }])).await;
    let path = format!("/v1/search/clusters/{id}/connectors/roll-stream");
    let (code, v) = e.call(reqwest::Method::POST, &path, Some(json!({ "stream": sid, "topic": "orders", "id": "bin", "id_from": "key" }))).await;
    assert_eq!(code, 201, "{v}");
    let j = e.job_done(&id, "bin").await;
    let dead = j["metadata"]["dead_lettered_count"].as_i64().unwrap_or(0);
    assert_eq!(e.count(&id, "content-orders").await + dead, 2, "two keys, one document: {j}");
}

/// Text values of control characters are escaped 6x in the records route's JSON (`\u0001`), so a
/// page answers far more than it was asked for: the connector asks for fewer records, one at a
/// time if it must, dead-letters them, and goes on.
#[tokio::test(flavor = "multi_thread")]
async fn records_too_large_for_a_page_never_wedge_the_connector() {
    let e = env().await;
    let s = streams(&e).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "wedge" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (st, _key, _secret) = s.broker.create_stream("ctl", Default::default()).unwrap();
    let sid = st.id.clone();
    let (code, v) = s.call("POST", &format!("/v1/streams/{sid}/topics"), json!({ "name": "orders", "partitions": 1 })).await;
    assert!(code < 300, "{code} {v}");
    let value = "\u{1}".repeat(900_000);
    for _ in 0..5 {
        s.produce(&sid, json!([{ "key": "k", "value": value }])).await;
    }
    let path = format!("/v1/search/clusters/{id}/connectors/roll-stream");
    let (code, v) = e.call(reqwest::Method::POST, &path, Some(json!({ "stream": sid, "topic": "orders", "id": "ctl" }))).await;
    assert_eq!(code, 201, "{v}");
    let j = e.job_done(&id, "ctl").await;
    assert_eq!(j["status"], "completed", "the connector is wedged: {j}");
    assert_eq!(j["metadata"]["dead_lettered_count"].as_i64(), Some(5), "{j}");
}

/// `id_from: key`: each key is one document holding its latest record, a record with a key and no
/// value (a tombstone) deletes it, and a record without a key goes to the dead letter.
#[tokio::test(flavor = "multi_thread")]
async fn keys_are_documents_and_tombstones_delete_them() {
    let e = env().await;
    let s = streams(&e).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "keyed" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (st, _key, _secret) = s.broker.create_stream("people", Default::default()).unwrap();
    let sid = st.id.clone();
    let (code, v) = s.call("POST", &format!("/v1/streams/{sid}/topics"), json!({ "name": "orders", "partitions": 1 })).await;
    assert!(code < 300, "{code} {v}");
    s.produce(&sid, json!([
        { "key": "ann", "value": { "city": "Oslo" } },
        { "key": "bob", "value": { "city": "Rome" } },
        { "key": "ann", "value": { "city": "Lima" } },
        { "key": "bob", "value": null },
        { "value": { "city": "nowhere" } },
    ]))
    .await;
    let path = format!("/v1/search/clusters/{id}/connectors/roll-stream");
    let (code, v) = e.call(reqwest::Method::POST, &path, Some(json!({ "stream": sid, "topic": "orders", "id": "people", "id_from": "key" }))).await;
    assert_eq!(code, 201, "{v}");
    let j = e.job_done(&id, "people").await;
    assert_eq!((j["status"].as_str(), j["metadata"]["dead_lettered_count"].as_i64()), (Some("completed"), Some(1)), "{j}");
    assert_eq!(e.count(&id, "content-orders").await, 1);
    let ann = e.console(&id, "GET", "/content-orders/_doc/ann", None).await;
    assert_eq!(ann["_source"]["city"], "Lima", "{ann}");
    // bob's document came and went in one page; a later tombstone deletes an indexed one.
    s.produce(&sid, json!([{ "key": "ann", "value": null }])).await;
    e.console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "people" }))).await;
    let j = e.job_done(&id, "people").await;
    assert_eq!((j["status"].as_str(), j["deleted_document_count"].as_i64()), (Some("completed"), Some(1)), "{j}");
    assert_eq!(e.count(&id, "content-orders").await, 0);
}

/// A cluster that keeps refusing the page's writes (here every item a 5xx, as a full write pool's
/// 429 would) gets the same page again after a backoff, and past the tries the job fails with its
/// cursor where it was: nothing is lost, and the next sync sends the page once the cluster takes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cluster_that_pushes_back_keeps_the_cursor() {
    let e = env_with(|cfg| cfg.node_settings.push((search_es::xpack::entsearch::sync::stream::BACKOFF_MS.into(), "5".into()))).await;
    let s = streams(&e).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "busy" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (st, _key, _secret) = s.broker.create_stream("busy", Default::default()).unwrap();
    let sid = st.id.clone();
    let (code, v) = s.call("POST", &format!("/v1/streams/{sid}/topics"), json!({ "name": "orders", "partitions": 1 })).await;
    assert!(code < 300, "{code} {v}");
    let path = format!("/v1/search/clusters/{id}/connectors/roll-stream");
    let (code, v) = e.call(reqwest::Method::POST, &path, Some(json!({ "stream": sid, "topic": "orders", "id": "busy" }))).await;
    assert_eq!(code, 201, "{v}");
    e.job_done(&id, "busy").await;
    // Every document refused with a 500 while the connector's pipeline is the failing one.
    e.console(&id, "PUT", "/_ingest/pipeline/refuse", Some(json!({ "processors": [{ "fail": { "message": "not now" } }] }))).await;
    let pipeline = json!({ "pipeline": { "name": "refuse", "extract_binary_content": false, "reduce_whitespace": false, "run_ml_inference": false } });
    e.console(&id, "PUT", "/_connector/busy/_pipeline", Some(pipeline)).await;
    s.produce(&sid, json!([{ "key": "a", "value": { "n": 1 } }, { "key": "b", "value": { "n": 2 } }])).await;
    e.console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "busy" }))).await;
    let j = e.job_done(&id, "busy").await;
    assert_eq!(j["status"], "error", "{j}");
    assert!(j["error"].as_str().unwrap().contains("kept refusing writes"), "{j}");
    assert_eq!(j["metadata"]["backpressure_retries"].as_i64(), Some(8), "{j}");
    assert_eq!((e.count(&id, "content-orders").await, e.count(&id, "content-orders-dead-letter").await), (0, -1), "nothing indexed, nothing dead-lettered");
    // The cluster takes writes again: the next sync sends the page the cursor held.
    e.console(&id, "DELETE", "/_ingest/pipeline/refuse", None).await;
    e.console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "busy" }))).await;
    let j = e.job_done(&id, "busy").await;
    assert_eq!((j["status"].as_str(), j["indexed_document_count"].as_i64()), (Some("completed"), Some(2)), "{j}");
    assert_eq!(e.count(&id, "content-orders").await, 2);
}

/// A node whose sweep looks often (a test's override of the one-minute floor).
async fn waking_env() -> Env {
    env_with(|c| {
        c.job_wake_interval = Some(Duration::from_millis(100));
        c.stream_wake_look = Duration::from_millis(200);
    })
    .await
}

/// Cluster `name` (idle after a second) with topic `orders` of a new stream linked by a token that
/// reads it, its first records indexed, asleep. The cluster's id and the stream's.
async fn linked_and_asleep(e: &Env, s: &Streams, name: &str) -> (String, String) {
    let c = e.post("/v1/search/clusters", json!({ "name": name, "idle_timeout_s": 1 })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (st, _key, _secret) = s.broker.create_stream(name, Default::default()).unwrap();
    let sid = st.id.clone();
    let (code, v) = s.call("POST", &format!("/v1/streams/{sid}/topics"), json!({ "name": "orders", "partitions": 1 })).await;
    assert!(code < 300, "{code} {v}");
    s.produce(&sid, json!([{ "key": "a", "value": { "n": 1 } }, { "key": "b", "value": { "n": 2 } }])).await;
    s.allow("operator-token:tok_t", &sid);
    let token = json!([{ "product": "search", "resources": [{ "id": id }], "actions": { "write": "allow", "read": "allow" } }]).to_string();
    let link = json!({ "stream": sid, "topic": "orders", "id": "feed", "interval": "* * * * * ?" });
    let r = e.http.post(format!("{}/v1/search/clusters/{id}/connectors/roll-stream", e.api)).header("x-test-grant", token.as_str()).json(&link).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 201, "{}", r.text().await.unwrap());
    e.job_done(&id, "feed").await;
    assert_eq!(e.count(&id, "content-orders").await, 2);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while loaded(e, name) {
        assert!(std::time::Instant::now() < deadline, "the cluster never slept");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (id, sid)
}

fn loaded(e: &Env, name: &str) -> bool {
    e.control.node.loaded().iter().any(|l| **l == *name)
}

/// How many times cluster `name` loads within `secs` seconds (nothing else asks for it).
async fn wakes_within(e: &Env, name: &str, secs: u64) -> usize {
    let (mut n, mut was) = (0, loaded(e, name));
    let end = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < end {
        let now = loaded(e, name);
        n += usize::from(now && !was);
        was = now;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    n
}

/// A maker who can no longer read the stream wakes nothing, however many records arrive, and their
/// row backs off rather than ask roll-access at every look.
#[tokio::test(flavor = "multi_thread")]
async fn a_maker_who_lost_read_wakes_nothing() {
    let e = waking_env().await;
    let s = streams(&e).await;
    let (id, sid) = linked_and_asleep(&e, &s, "revoked").await;
    s.readers.lock().unwrap().clear();
    s.produce(&sid, json!([{ "key": "c", "value": { "n": 3 } }])).await;
    assert_eq!(wakes_within(&e, "revoked", 3).await, 0, "woken for a maker who can't read the stream");
    let rows = e.control.store.stream_wakes(&id).await.unwrap();
    assert!(rows[0].fails >= 2 && rows[0].woke_for.is_none(), "refused looks back off: {rows:?}");
}

/// A wake whose sync can't move the cursor (the topic's ends past anything a read from it gets)
/// isn't asked for again for the same ends: one wake, not one a look.
#[tokio::test(flavor = "multi_thread")]
async fn a_wake_that_reads_nothing_isnt_repeated() {
    let e = waking_env().await;
    let s = streams(&e).await;
    let (id, _) = linked_and_asleep(&e, &s, "stuck").await;
    s.phantom.store(5, std::sync::atomic::Ordering::SeqCst);
    let (mut wakes, mut was) = (0, false);
    let mut look = |wakes: &mut usize| {
        let now = loaded(&e, "stuck");
        *wakes += usize::from(now && !was);
        was = now;
        now
    };
    // The wake, its sync that reads nothing, and the cluster asleep again with that wake counted
    // against its row: however long a busy host takes over it.
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let up = look(&mut wakes);
        let rows = e.control.store.stream_wakes(&id).await.unwrap();
        if !up && rows.first().is_some_and(|r| r.woke_for.is_some() && r.fails >= 1) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the wake that read nothing never ended: {wakes} wakes, {rows:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Many looks later (one every 200 ms), the same ends haven't woken it again.
    let end = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < end {
        look(&mut wakes);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(wakes, 1, "a wake that read nothing was repeated");
}
