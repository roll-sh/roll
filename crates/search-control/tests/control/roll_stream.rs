//! A roll stream's topic into a cluster's index (`roll_stream`, docs/search/guides/roll-streams.md):
//! a real stream broker in process, read through its own records route as rolld wires it
//! (`search_control::streams::Routed`), with roll-access's answer for the maker faked.

use super::*;
use std::collections::HashSet;
use std::sync::Mutex;

struct Streams {
    broker: Arc<stream_broker::Broker>,
    router: axum::Router,
    /// The makers roll-access lets read every stream here.
    readers: Arc<Mutex<HashSet<String>>>,
}

async fn streams(e: &Env) -> Streams {
    // Under the env's home, which goes with it.
    let dir = e.home.join("streams");
    std::fs::create_dir_all(&dir).unwrap();
    let broker = stream_broker::Broker::new(stream_broker::Config::local(dir.clone())).await.unwrap();
    // Its background work: group-committed fsyncs (acknowledged writes), uploads.
    tokio::spawn(broker.clone().run());
    let router = stream_broker::http::router(broker.clone());
    let routes = Arc::new(std::sync::OnceLock::new());
    let _ = routes.set(router.clone());
    let readers = Arc::new(Mutex::new(HashSet::from(["operator".to_string()])));
    let (b, r) = (broker.clone(), readers.clone());
    e.control.set_streams(Arc::new(search_control::streams::Routed {
        routes,
        resolve: Arc::new(move |s: &str, t: &str| {
            b.find_stream(s).filter(|x| x.topic(t).is_some()).map(|x| x.id.clone()).ok_or_else(|| search_control::streams::Failure::Refused(format!("no topic {t} in {s}")))
        }),
        reaches: Arc::new(move |maker: &str, _stream: &str| r.lock().unwrap().contains(maker)),
    }));
    Streams { broker, router, readers }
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

    // A token with write on the cluster but nothing on the stream: refused, nothing made.
    let cluster_only = json!([{ "product": "search", "resources": [{ "id": id }], "actions": { "write": "allow", "read": "allow" } }]).to_string();
    let r = e.http.post(format!("{}{path}", e.api)).header("x-test-grant", cluster_only).json(&link).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 403, "{}", r.text().await.unwrap());
    // A token that reads the stream too, but whose maker roll-access doesn't let read it.
    let both = json!([
        { "product": "search", "resources": [{ "id": id }], "actions": { "write": "allow" } },
        { "product": "streams", "resources": [{ "id": sid }], "actions": { "read": "allow" } },
    ])
    .to_string();
    let r = e.http.post(format!("{}{path}", e.api)).header("x-test-grant", both.clone()).json(&link).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 403);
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
    s.readers.lock().unwrap().insert("operator-token:tok_t".into());
    let r = e.http.post(format!("{}{path}", e.api)).header("x-test-grant", both).json(&link).send().await.unwrap();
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
