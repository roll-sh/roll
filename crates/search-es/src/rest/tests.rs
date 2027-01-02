//! REST framing tests: headers, rendering, the dialect, and what the handler future must be.

use super::*;
use crate::cluster::Cluster;

async fn run(c: &Cluster, method: &str, uri: &str, body: Option<&str>) -> EsResponse {
    let req = match body {
        Some(b) => EsRequest::json(method, uri, b.to_string()),
        None => EsRequest::new(method, uri),
    };
    handle(c, req).await
}

fn text(r: &EsResponse) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

#[tokio::test]
async fn pretty_filter_path_and_opaque_id() {
    let c = Cluster::in_memory("t").await;
    let mut req = EsRequest::new("GET", "/_cluster/health?filter_path=status,number_of_nodes&pretty");
    req.headers.push(("X-Opaque-Id".into(), "abc".into()));
    let r = handle(&c, req).await;
    assert_eq!(r.status, 200);
    assert_eq!(text(&r), "{\n  \"status\" : \"green\",\n  \"number_of_nodes\" : 1\n}\n");
    assert_eq!(r.header("X-Opaque-Id"), Some("abc"));
}

#[test]
fn handle_future_is_send() {
    fn assert_send<T: Send>(_: T) {}
    let c: &'static Cluster = Box::leak(Box::new(futures_lite_block_on_cluster()));
    assert_send(handle(c, EsRequest::new("GET", "/")));
}

fn futures_lite_block_on_cluster() -> Cluster {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(Cluster::in_memory("send"))
}

#[tokio::test]
async fn opensearch_dialect() {
    let mut cfg = crate::cluster::ClusterConfig::new("os");
    cfg.dialect = crate::cluster::Dialect::OpenSearch;
    let c = Cluster::open(cfg, std::sync::Arc::new(crate::cluster::MemoryStore::new())).await.unwrap();
    let r = run(&c, "GET", "/?pretty=false", None).await;
    assert_eq!(r.header("X-elastic-product"), None);
    let b = r.body_json();
    assert_eq!(b.pointer(&["version", "distribution"]).and_then(Value::as_str), Some("opensearch"));
    assert_eq!(b.get("tagline").and_then(Value::as_str), Some(crate::version::OPENSEARCH_TAGLINE));
    // Errors carry no product header either.
    let r = run(&c, "GET", "/missing", None).await;
    assert_eq!(r.status, 404);
    assert_eq!(r.header("X-elastic-product"), None);
}

#[tokio::test]
async fn head_reports_the_get_length() {
    let c = Cluster::in_memory("t").await;
    run(&c, "PUT", "/idx", None).await;
    let get = run(&c, "GET", "/idx", None).await;
    let head = run(&c, "HEAD", "/idx", None).await;
    assert!(head.head);
    assert_eq!(head.body.len(), get.body.len());
    let root = run(&c, "HEAD", "/", None).await;
    assert_eq!(root.status, 200);
    assert!(root.body.ends_with(b"}\n"), "GET / is pretty by default");
}

#[tokio::test]
async fn deprecation_warnings_and_product_origin() {
    let c = Cluster::in_memory("t").await;
    let r = run(&c, "PUT", "/.dotted", None).await;
    let w = r.header("Warning").unwrap();
    assert!(w.starts_with("299 Elasticsearch-9.5.5-"), "{w}");
    assert!(w.ends_with("\"Index [.dotted] name begins with a dot (.), which is deprecated, and will not be allowed in a future Elasticsearch version.\""));
    let mut req = EsRequest::new("PUT", "/.dotted2");
    req.headers.push(("X-elastic-product-origin".into(), "kibana".into()));
    let r = handle(&c, req).await;
    assert_eq!(r.header("Warning"), None);
}

#[tokio::test]
async fn stack_traces_name_the_index() {
    let c = Cluster::in_memory("t").await;
    let r = run(&c, "GET", "/nope/_settings?error_trace=true", None).await;
    let v = r.body_json();
    assert_eq!(
        v.pointer(&["error", "stack_trace"]).and_then(|s| s.as_str()),
        Some("[nope] org.elasticsearch.index.IndexNotFoundException: no such index [nope]")
    );
}

#[tokio::test]
async fn shared_nodes_report_synthetic_metrics() {
    // The default: nothing about the host (its disks, memory, load) reaches a tenant.
    let c = Cluster::in_memory("t").await;
    let v = run(&c, "GET", "/_nodes/stats/fs,os,process", None).await.body_json();
    let node = v.get("nodes").and_then(|n| n.as_object()).and_then(|n| n.values().next()).cloned().unwrap();
    assert_eq!(node.pointer(&["fs", "total", "total_in_bytes"]).and_then(|x| x.as_i64()), Some(1 << 40));
    assert_eq!(node.pointer(&["os", "mem", "total_in_bytes"]).and_then(|x| x.as_i64()), Some(1 << 30));
    assert_eq!(node.pointer(&["os", "mem", "used_in_bytes"]).and_then(|x| x.as_i64()), Some(0));
    // A dedicated node reports its own.
    let mut cfg = crate::cluster::ClusterConfig::new("t");
    cfg.host_metrics = true;
    let c = Cluster::open(cfg, std::sync::Arc::new(crate::cluster::MemoryStore::new())).await.unwrap();
    let v = run(&c, "GET", "/_nodes/stats/os", None).await.body_json();
    let node = v.get("nodes").and_then(|n| n.as_object()).and_then(|n| n.values().next()).cloned().unwrap();
    if cfg!(target_os = "linux") {
        assert_ne!(node.pointer(&["os", "mem", "total_in_bytes"]).and_then(|x| x.as_i64()), Some(1 << 30));
    }
}

/// What stays free at a spend cap is a list of reads, in both dialects: a GET that runs work isn't.
#[test]
fn reads_free_at_a_spend_cap() {
    let (es, os) = (Dialect::Elasticsearch, Dialect::OpenSearch);
    for (d, m, p) in [(es, "GET", "/_cat/indices"), (es, "GET", "/i/_mapping"), (es, "HEAD", "/i/_doc/1"), (es, "GET", "/_security/api_key"), (os, "GET", "/_plugins/_security/api/internalusers"), (os, "GET", "/_plugins/_ism/policies")] {
        assert!(reads_only(d, m, p), "{m} {p}");
    }
    for (d, m, p) in [(es, "GET", "/i/_search"), (es, "GET", "/_scripts/painless/_execute"), (es, "GET", "/_ingest/pipeline/_simulate"), (es, "GET", "/_cat/count"), (es, "POST", "/_cat/indices"), (os, "PUT", "/_plugins/_security/api/internalusers/x")] {
        assert!(!reads_only(d, m, p), "{m} {p}");
    }
}

/// The list that says so is read by an API's number.
#[test]
fn what_only_describes_or_waits_stays_on_the_reactor() {
    assert!(routes::ALL_APIS.iter().enumerate().all(|(i, a)| *a as usize == i));
    for (api, stays) in [(Api::Info, true), (Api::Get, true), (Api::ClusterHealth, true), (Api::InferenceInference, true), (Api::Index, true), (Api::Search, false), (Api::Bulk, false), (Api::ScriptsPainlessExecute, false), (Api::IndicesAnalyze, false), (Api::RenderSearchTemplate, false), (Api::IngestSimulate, false)] {
        assert_eq!(super::stays_on_reactor(api), stays, "{}", api.name());
    }
}

/// A disconnect stops a search and anything else that only reads; every write, an inference
/// call and a `DELETE` of a scroll or a point in time complete, as on Elasticsearch.
#[test]
fn what_a_disconnect_stops() {
    let (es, os) = (Dialect::Elasticsearch, Dialect::OpenSearch);
    let stops = [
        (es, "POST", "/i/_search"),
        (es, "POST", "/_async_search"),
        (es, "POST", "/i/_pit?keep_alive=1m"),
        (os, "POST", "/i/_search/point_in_time?keep_alive=1m"),
        (es, "POST", "/_query"),
        (es, "POST", "/_analyze"),
        (es, "POST", "/_transform/_preview"),
        (es, "POST", "/_ml/datafeeds/d/_preview"),
        (es, "POST", "/_ml/trained_models/m/_infer"),
        (es, "POST", "/_sql/translate"),
        (es, "POST", "/_render/template"),
        (es, "POST", "/_scripts/painless/_execute"),
        (es, "POST", "/_ingest/pipeline/p/_simulate"),
        (es, "POST", "/_security/_query/api_key"),
    ];
    let completes = [
        (es, "PUT", "/i/_doc/1"),
        (es, "POST", "/i/_update/1"),
        (es, "DELETE", "/i/_doc/1"),
        (es, "POST", "/_bulk"),
        (es, "POST", "/i/_update_by_query"),
        (es, "PUT", "/i"),
        (es, "POST", "/i/_flush"),
        (es, "PUT", "/_inference/text_embedding/e"),
        (es, "POST", "/_inference/text_embedding/e"),
        (es, "POST", "/_inference/chat_completion/e/_stream"),
        (es, "DELETE", "/_search/scroll"),
        (es, "DELETE", "/_pit"),
        (es, "POST", "/_sql/close"),
        (os, "POST", "/_plugins/_ml/models/m/_predict"),
    ];
    for (d, m, uri) in stops {
        assert!(on_disconnect(d, m, uri).stops, "{m} {uri} should stop with its client");
    }
    for (d, m, uri) in completes {
        assert!(!on_disconnect(d, m, uri).stops, "{m} {uri} should complete");
    }
    for (m, uri, apart) in [("POST", "/i/_search", true), ("POST", "/_analyze", true), ("GET", "/_analyze", true), ("GET", "/i/_doc/1", false), ("GET", "/i/_flush", false), ("POST", "/_bulk", false)] {
        assert_eq!(on_disconnect(es, m, uri).apart, apart, "{m} {uri}");
    }
    // Every route of both dialects: no `PUT` or `DELETE` stops, nothing whose action writes
    // stops, and a `_flush` (a `GET` one too) completes.
    let mut wrong = Vec::new();
    for d in [es, os] {
        for api in routes::ALL_APIS {
            for ps in api.spec_in(d).paths {
                let mut path = String::new();
                let mut rest = ps.path;
                while let Some(i) = rest.find('{') {
                    let j = i + rest[i..].find('}').unwrap();
                    path.push_str(&rest[..i]);
                    path.push_str(match &rest[i + 1..j] {
                        "index" => "i",
                        "task_type" => "text_embedding",
                        _ => "x1",
                    });
                    rest = &rest[j + 1..];
                }
                path.push_str(rest);
                for m in Method::ALL.into_iter().filter(|m| ps.methods & m.bit() != 0) {
                    let Routed::Found(r) = routes::route_in(d, m, &path) else { continue };
                    let action = crate::xpack::security::privileges::action_of(r.api.name()).1;
                    let completes = matches!(m.as_str(), "PUT" | "DELETE") || (action.starts_with("indices:data/write/") && r.api != Api::SimulateIngest) || r.api == Api::IndicesFlush;
                    if completes && on_disconnect(d, m.as_str(), &path).stops {
                        wrong.push(format!("{d:?} {} {path} ({action})", m.as_str()));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "these stop with their client but change something:\n{}", wrong.join("\n"));
}
