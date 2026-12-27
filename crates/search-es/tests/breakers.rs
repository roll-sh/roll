//! Circuit breakers against Elasticsearch 9.5.5 captures (`tests/fixtures/breakers.json`):
//! `inflight_requests` charges every request body (with its overhead of 2) and refuses one past
//! its limit with Elasticsearch's text and byte counts, except on the handlers Elasticsearch
//! lets through; the `parent` breaker checks each charge; `_nodes/stats` lists the breakers in
//! Elasticsearch's order with live numbers. ES|QL and aggregations charge what they build to
//! `request` and through it to the node's budget, and give it back when the request ends; a
//! tenant's `request` limit is held to the operator's maximum. `_bulk`'s documents prepared
//! ahead are charged while held and prepared no further when there's no room, never failing
//! the request or counting a trip. Hits, `_mget`'s documents and rendered buckets are charged
//! until the answer is written.

use search_es::json::{Value, parse};
use search_es::{Cluster, ClusterConfig, EsRequest, MemoryStore};
use std::sync::Arc;

async fn call(c: &Cluster, method: &str, uri: &str, body: Option<&[u8]>) -> (u16, Value) {
    let mut r = EsRequest::new(method, uri);
    if let Some(b) = body {
        r.headers.push(("content-type".into(), "application/json".into()));
        r.body = b.to_vec().into();
    }
    let resp = search_es::handle(c, r).await;
    let v = parse(&resp.body).ok().flatten().unwrap_or(Value::Str(String::from_utf8_lossy(&resp.body).into_owned()));
    (resp.status, v)
}

fn captured(key: &str) -> (u16, Value) {
    let all = parse(include_bytes!("fixtures/breakers.json")).unwrap().unwrap();
    match all.get(key).cloned() {
        Some(Value::Arr(mut a)) if a.len() == 2 => {
            let body = a.pop().unwrap();
            (a[0].as_i64().unwrap() as u16, body)
        }
        other => panic!("{key}: {other:?}"),
    }
}

fn at<'a>(v: &'a Value, path: &str) -> &'a Value {
    let mut cur = v;
    for p in path.split('.') {
        cur = match cur {
            Value::Arr(a) => p.parse::<usize>().ok().and_then(|i| a.get(i)).unwrap_or(&Value::Null),
            Value::Obj(m) if p == "*" => m.values().next().unwrap_or(&Value::Null),
            other => other.get(p).unwrap_or(&Value::Null),
        };
    }
    cur
}

/// Breaker names in order, with the keys each reports.
fn names_and_keys(breakers: &Value) -> Vec<(String, Vec<String>)> {
    match breakers {
        Value::Obj(m) => m.iter().map(|(k, v)| (k.clone(), v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default())).collect(),
        _ => Vec::new(),
    }
}

/// Every number (and size unit after it) in `s` replaced by `N`: what differs between two heaps.
fn numbers_masked(s: &str) -> String {
    let mut out = digits_masked(s);
    for unit in ["Npb", "Ntb", "Ngb", "Nmb", "Nkb", "Nb"] {
        out = out.replace(unit, "N");
    }
    out
}

fn digits_masked(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_num = false;
    for c in s.chars() {
        if c.is_ascii_digit() || (in_num && c == '.') {
            if !in_num {
                out.push('N');
                in_num = true;
            }
        } else {
            in_num = false;
            out.push(c);
        }
    }
    out
}

#[tokio::test]
async fn in_flight_and_parent_breakers_trip_like_elasticsearch() {
    let c = Cluster::open(ClusterConfig::new("breakers"), Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/brk", Some(br#"{"settings":{"number_of_shards":1,"number_of_replicas":0}}"#)).await;
    let (_, stats) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers", None).await;
    assert_eq!(names_and_keys(at(&stats, "nodes.*.breakers")), names_and_keys(at(&captured("stats_default").1, "nodes.*.breakers")));

    let set = |limit: &str| format!(r#"{{"persistent":{{"network.breaker.inflight_requests.limit":{limit}}}}}"#);
    let (s, _) = call(&c, "PUT", "/_cluster/settings", Some(set(r#""100b""#).as_bytes())).await;
    assert_eq!(s, 200);
    let doc = format!(r#"{{"field":"{}"}}"#, "a".repeat(105));
    assert_eq!(call(&c, "POST", "/brk/_doc", Some(doc.as_bytes())).await, captured("in_flight_document"));
    let search = br#"{"query":{"match_all":{}},"size":1,"from":0,"track_total_hits":true,"_source":true,"timeout":"1m"}"#;
    assert_eq!(call(&c, "POST", "/brk/_search", Some(search)).await, captured("in_flight_search"));
    // Health and node stats are never refused.
    let (s, _) = call(&c, "GET", "/_cluster/health/brk", None).await;
    assert_eq!(s, captured("in_flight_exempt_health").0);
    let (_, v) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers.inflight_requests", None).await;
    let es = captured("in_flight_stats").1;
    for k in ["limit_size_in_bytes", "limit_size", "estimated_size_in_bytes", "overhead"] {
        assert_eq!(at(&v, &format!("nodes.*.breakers.inflight_requests.{k}")), at(&es, &format!("nodes.*.breakers.inflight_requests.{k}")), "{k}");
    }
    // (The reference node had tripped twice before the capture.)
    assert_eq!(at(&v, "nodes.*.breakers.inflight_requests.tripped").as_i64(), Some(2));
    // Small bodies pass, and their charge is released once answered.
    call(&c, "PUT", "/_cluster/settings", Some(set("null").as_bytes())).await;
    let (s, _) = call(&c, "POST", "/brk/_doc?refresh=true", Some(br#"{"f":"short"}"#)).await;
    assert_eq!(s, 201);
    let (_, v) = call(&c, "GET", "/_nodes/stats/breaker", None).await;
    assert_eq!(at(&v, "nodes.*.breakers.inflight_requests.estimated_size_in_bytes").as_i64(), Some(0));

    // The parent sums the children: a body over `indices.breaker.total.limit` trips it.
    call(&c, "PUT", "/_cluster/settings", Some(br#"{"persistent":{"indices.breaker.total.limit":"1b"}}"#)).await;
    let (s, v) = call(&c, "POST", "/brk/_doc", Some(br#"{"f":"short"}"#)).await;
    let (es_status, es) = captured("parent_cat");
    assert_eq!(s, es_status);
    assert_eq!(at(&v, "error.type"), at(&es, "error.type"));
    assert_eq!(numbers_masked(at(&v, "error.reason").as_str().unwrap()), numbers_masked(at(&es, "error.reason").as_str().unwrap()));
    assert_eq!(
        at(&v, "error.reason").as_str().unwrap().split(", real usage").next(),
        Some("[parent] Data too large, data for [<http_request>] would be [26/26b], which is larger than the limit of [1/1b]")
    );
    assert_eq!((at(&v, "error.bytes_wanted").as_i64(), at(&v, "error.bytes_limit").as_i64(), at(&v, "error.durability").as_str()), (Some(26), Some(1), Some("TRANSIENT")));
    let (s, _) = call(&c, "GET", "/_cluster/settings", None).await;
    assert_eq!(s, 200, "settings can still be fixed");
    let (_, v) = call(&c, "GET", "/_nodes/stats/breaker", None).await;
    assert_eq!(at(&v, "nodes.*.breakers.parent.tripped").as_i64(), Some(1));
    call(&c, "PUT", "/_cluster/settings", Some(br#"{"persistent":{"indices.breaker.total.limit":null}}"#)).await;
    let (s, _) = call(&c, "POST", "/brk/_doc", Some(br#"{"f":"short"}"#)).await;
    assert_eq!(s, 201);
}

/// 10,000 documents whose messages `VALUES` collects into about 2 MB, as in the capture.
async fn esql_logs(request_memory: Option<Arc<search_es::breaker::MemoryBudget>>, node_settings: &[(&str, &str)]) -> Cluster {
    let mut cfg = ClusterConfig::new("esql-breakers");
    cfg.request_memory = request_memory;
    cfg.node_settings = node_settings.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/logs", Some(br#"{"mappings":{"properties":{"host":{"type":"keyword"},"message":{"type":"keyword"}}}}"#)).await;
    let mut bulk = String::new();
    for i in 0..10_000 {
        bulk.push_str(&format!("{{\"index\":{{}}}}\n{{\"host\":\"h{}\",\"message\":\"message number {i} {}\"}}\n", i % 10, "x".repeat(150)));
    }
    let (s, _) = call(&c, "POST", "/logs/_bulk?refresh=true", Some(bulk.as_bytes())).await;
    assert_eq!(s, 200);
    c
}

const VALUES_BY: &[u8] = br#"{"query":"FROM logs | STATS v = VALUES(message) BY host | LIMIT 1"}"#;

/// Elasticsearch's refusal with its numbers and the label of the structure that crossed the
/// limit masked (both depend on where the query was when it did).
fn refusal_masked(v: &Value) -> (String, String, Value, Value) {
    let reason = at(v, "error.reason").as_str().unwrap_or_default();
    let label = reason.split_once("data for [").and_then(|(_, r)| r.split_once("] would be")).map_or(String::new(), |(l, _)| l.to_string());
    (at(v, "error.root_cause.0.type").to_es_string(), numbers_masked(&reason.replace(&format!("[{label}]"), "[L]")), at(v, "error.durability").clone(), Value::Bool(at(v, "error.bytes_wanted").as_i64() > at(v, "error.bytes_limit").as_i64()))
}

#[tokio::test]
async fn esql_trips_the_request_breaker_and_gives_its_memory_back() {
    let c = esql_logs(None, &[]).await;
    let (s, _) = call(&c, "POST", "/_query", Some(VALUES_BY)).await;
    assert_eq!(s, 200, "under the default limit");
    call(&c, "PUT", "/_cluster/settings", Some(br#"{"persistent":{"indices.breaker.request.limit":"1mb"}}"#)).await;
    let (s, v) = call(&c, "POST", "/_query", Some(VALUES_BY)).await;
    let (es_status, es) = captured("esql_values_by");
    assert_eq!(s, es_status);
    assert_eq!(refusal_masked(&v), refusal_masked(&es), "{v:?}");
    let (_, stats) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers.request", None).await;
    assert_eq!(at(&stats, "nodes.*.breakers.request.estimated_size_in_bytes").as_i64(), Some(0), "{stats:?}");
}

/// What a wildcard, a regular expression or a fuzzy word takes to match is charged, in a query
/// and in a suggester, and given back once the search is answered.
#[tokio::test]
async fn a_searchs_automata_are_charged_until_its_answered() {
    let c = Cluster::open(ClusterConfig::new("automata"), Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/docs", Some(br#"{"mappings":{"properties":{"k":{"type":"keyword"},"c":{"type":"completion"}}}}"#)).await;
    let (s, v) = call(&c, "POST", "/docs/_doc?refresh=true", Some(br#"{"k":"elasticsearch","c":"elasticsearch"}"#)).await;
    assert_eq!(s, 201, "{v:?}");
    let search = async |body: &str| call(&c, "POST", "/docs/_search?request_cache=false", Some(body.as_bytes())).await;
    for limit in ["null", "\"1kb\""] {
        let body = format!(r#"{{"persistent":{{"indices.breaker.request.limit":{limit}}}}}"#);
        assert_eq!(call(&c, "PUT", "/_cluster/settings", Some(body.as_bytes())).await.0, 200);
        assert_eq!(search(r#"{"query":{"term":{"k":"elasticsearch"}}}"#).await.0, 200);
        for body in [
            r#"{"query":{"fuzzy":{"k":{"value":"elasticsaerch","fuzziness":2}}}}"#,
            r#"{"query":{"wildcard":{"k":"elastic*r?h"}}}"#,
            r#"{"query":{"bool":{"filter":{"regexp":{"k":"elastic(search|al)"}}}}}"#,
            r#"{"query":{"term":{"k":{"value":"ElasticSearch","case_insensitive":true}}}}"#,
            r#"{"query":{"query_string":{"query":"k:elasticsaerch~2","lenient":true}}}"#,
            r#"{"size":0,"aggs":{"a":{"terms":{"field":"k","include":"elastic.*","exclude":".*-old"}}}}"#,
            r#"{"suggest":{"s":{"text":"elasticsaerch","term":{"field":"k"}}}}"#,
            r#"{"suggest":{"s":{"prefix":"elasticsaer","completion":{"field":"c","fuzzy":{"fuzziness":2}}}}}"#,
        ] {
            let (s, v) = search(body).await;
            match limit {
                "null" => assert!(s == 200 && v.to_json().contains("\"elasticsearch\""), "{body}: {s} {v:?}"),
                _ => assert!(s == 429 && v.to_json().contains("data for [<automaton>] would be"), "{body}: {s} {v:?}"),
            }
        }
    }
    let (_, stats) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers.request", None).await;
    assert_eq!(at(&stats, "nodes.*.breakers.request.estimated_size_in_bytes").as_i64(), Some(0), "{stats:?}");
}

/// The shards of a search share the DFA of its patterns, never that there was no room for it:
/// each one asks for itself, and says so.
#[tokio::test]
async fn every_shard_without_room_for_a_pattern_says_so() {
    let c = Cluster::open(ClusterConfig::new("patterned"), Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/docs", Some(br#"{"settings":{"index.number_of_shards":3},"mappings":{"properties":{"k":{"type":"keyword"}}}}"#)).await;
    for (id, k) in ["logs-a", "logs-old", "metrics-a", "traces-a"].iter().enumerate() {
        let (s, v) = call(&c, "PUT", &format!("/docs/_doc/{id}?refresh=true"), Some(format!(r#"{{"k":"{k}"}}"#).as_bytes())).await;
        assert_eq!(s, 201, "{v:?}");
    }
    let body = br#"{"size":0,"aggs":{"a":{"terms":{"field":"k","include":"(logs|metrics)-.*","exclude":".*-old","order":{"_key":"asc"}}}}}"#;
    for (limit, room) in [("\"4kb\"", false), ("null", true)] {
        let set = format!(r#"{{"persistent":{{"indices.breaker.request.limit":{limit}}}}}"#);
        assert_eq!(call(&c, "PUT", "/_cluster/settings", Some(set.as_bytes())).await.0, 200);
        let (s, v) = call(&c, "POST", "/docs/_search?request_cache=false", Some(body)).await;
        let json = v.to_json();
        if room {
            let keys: Vec<_> = (0..3).filter_map(|i| at(&v, &format!("aggregations.a.buckets.{i}.key")).as_str()).collect();
            assert_eq!((s, keys), (200, vec!["logs-a", "metrics-a"]), "{json}");
        } else {
            assert!(s == 429 && json.contains("data for [<automaton>] would be") && !json.contains("too_complex"), "{s} {json}");
        }
    }
}

/// A filter an aggregation had no room for leaves nothing behind either.
#[tokio::test]
async fn an_aggregations_filter_without_room_is_whole_the_next_time() {
    let c = Cluster::open(ClusterConfig::new("filtered"), Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/docs", Some(br#"{"settings":{"index.number_of_shards":1},"mappings":{"properties":{"k":{"type":"keyword"}}}}"#)).await;
    // As many documents in one segment as it takes for its filters to be kept.
    let docs: String = (0..10_000).map(|i| format!("{{\"index\":{{}}}}\n{{\"k\":\"{}\"}}\n", if i % 2 == 0 { "elasticsearch" } else { "lucene" })).collect();
    assert_eq!(call(&c, "POST", "/docs/_bulk?refresh=true", Some(docs.as_bytes())).await.0, 200);
    assert_eq!(call(&c, "POST", "/docs/_forcemerge?max_num_segments=1", None).await.0, 200);
    let filter = r#"{"fuzzy":{"k":{"value":"elasticsaerch","fuzziness":2,"rewrite":"constant_score"}}}"#;
    let agg = format!(r#"{{"size":0,"aggs":{{"a":{{"significant_terms":{{"field":"k","background_filter":{filter}}}}}}}}}"#);
    let limit = async |to: &str| {
        let body = format!(r#"{{"persistent":{{"indices.breaker.request.limit":{to}}}}}"#);
        assert_eq!(call(&c, "PUT", "/_cluster/settings", Some(body.as_bytes())).await.0, 200);
    };
    limit("\"1kb\"").await;
    for _ in 0..3 {
        let (s, v) = call(&c, "POST", "/docs/_search?request_cache=false", Some(agg.as_bytes())).await;
        assert!(s == 429 && v.to_json().contains("data for [<automaton>] would be"), "{s} {v:?}");
    }
    limit("null").await;
    let (s, v) = call(&c, "POST", "/docs/_search?size=0&request_cache=false", Some(format!(r#"{{"query":{{"bool":{{"filter":{filter}}}}}}}"#).as_bytes())).await;
    assert_eq!((s, at(&v, "hits.total.value").as_i64()), (200, Some(5_000)), "{v:?}");
    assert_eq!(call(&c, "POST", "/docs/_search?request_cache=false", Some(agg.as_bytes())).await.0, 200);
}

/// A percolate there was no room for leaves nothing behind: the next one finds its matches.
#[tokio::test]
async fn a_percolate_without_room_is_whole_the_next_time() {
    let c = Cluster::open(ClusterConfig::new("percolated"), Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/alerts", Some(br#"{"mappings":{"properties":{"q":{"type":"percolator"},"k":{"type":"keyword"}}}}"#)).await;
    let stored = br#"{"q":{"query_string":{"query":"k:elastic*r?h","lenient":true}}}"#;
    let (s, v) = call(&c, "POST", "/alerts/_doc?refresh=true", Some(stored)).await;
    assert_eq!(s, 201, "{v:?}");
    let body = br#"{"query":{"percolate":{"field":"q","document":{"k":"elasticsearch"}}}}"#;
    for (limit, matches) in [("\"4kb\"", None), ("null", Some(1))] {
        let set = format!(r#"{{"persistent":{{"indices.breaker.request.limit":{limit}}}}}"#);
        assert_eq!(call(&c, "PUT", "/_cluster/settings", Some(set.as_bytes())).await.0, 200);
        let (s, v) = call(&c, "POST", "/alerts/_search?request_cache=false", Some(body)).await;
        match matches {
            None => assert!(s == 429 && v.to_json().contains("data for [<automaton>] would be"), "{s} {v:?}"),
            some => assert_eq!((s, at(&v, "hits.total.value").as_i64()), (200, some), "{v:?}"),
        }
    }
}

/// A `-1` request limit on a cluster of a node with `node`'s budget, held to 1gb (far above the
/// node's budget: only the node can refuse), with 15,000 distinct keywords in `ids` (their terms
/// aggregation needs more than 512 KiB: 50,000 of them tripped 2 MiB).
async fn ids_cluster(name: &str, node: &Arc<search_es::breaker::MemoryBudget>) -> Cluster {
    let mut cfg = ClusterConfig::new(name);
    cfg.request_memory = Some(node.clone());
    cfg.node_settings = vec![(search_es::breaker::REQUEST_MAX_LIMIT.to_string(), "1gb".to_string())];
    let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/ids", Some(br#"{"mappings":{"properties":{"id":{"type":"keyword"},"cat":{"type":"keyword"}}}}"#)).await;
    for chunk in 0..6 {
        let mut bulk = String::new();
        for i in chunk * 2500..(chunk + 1) * 2500 {
            bulk.push_str(&format!("{{\"index\":{{}}}}\n{{\"id\":\"id-{i:08}\",\"cat\":\"c{}\"}}\n", i % 10));
        }
        assert_eq!(call(&c, "POST", "/ids/_bulk", Some(bulk.as_bytes())).await.0, 200);
    }
    assert_eq!(call(&c, "POST", "/ids/_refresh", None).await.0, 200);
    assert_eq!(call(&c, "PUT", "/_cluster/settings", Some(br#"{"persistent":{"indices.breaker.request.limit":"-1"}}"#)).await.0, 200);
    c
}

const TERMS_IDS: &[u8] = br#"{"size":0,"aggs":{"ids":{"terms":{"field":"id","size":15000}}}}"#;

/// The `[parent]` refusal a search gets when the node's budget refuses its aggregation: the
/// failure of every shard, or, when the reduce refuses it, the search phase's cause.
fn parent_refusal(s: u16, v: &Value) -> &Value {
    let cause = ["error", "error.caused_by", "error.failed_shards.0.reason"].into_iter().map(|p| at(v, p)).find(|c| at(c, "type").as_str() == Some("circuit_breaking_exception")).unwrap_or(&Value::Null);
    assert_eq!((s, at(cause, "type").as_str(), at(cause, "durability").as_str()), (429, Some("circuit_breaking_exception"), Some("TRANSIENT")), "{v:?}");
    assert!(at(cause, "reason").as_str().unwrap().starts_with("[parent] Data too large, data for ["), "{v:?}");
    cause
}

#[tokio::test]
async fn aggregations_are_held_to_the_node_budget_whatever_the_tenant_sets() {
    let node = search_es::breaker::MemoryBudget::new(512 << 10);
    let c = ids_cluster("agg-node", &node).await;
    let (s, v) = call(&c, "POST", "/ids/_search", Some(TERMS_IDS)).await;
    let cause = parent_refusal(s, &v);
    // In the cluster's own numbers: its own limit, nothing about the node's room.
    assert_eq!(at(cause, "bytes_limit").as_i64(), Some(1 << 30), "{v:?}");
    let (_, stats) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers", None).await;
    assert_eq!(at(&stats, "nodes.*.breakers.request.estimated_size_in_bytes").as_i64(), Some(0));
    assert_eq!(at(&stats, "nodes.*.breakers.parent.tripped").as_i64(), Some(1));
    assert_eq!(node.used(), 0);
}

#[tokio::test]
async fn the_tenants_request_limit_is_held_to_the_operators_maximum() {
    let mut cfg = ClusterConfig::new("clamp");
    cfg.request_memory = Some(search_es::breaker::MemoryBudget::new(4 << 20));
    let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
    assert_eq!(call(&c, "PUT", "/_cluster/settings", Some(br#"{"persistent":{"indices.breaker.request.limit":"-1"}}"#)).await.0, 200);
    let (_, settings) = call(&c, "GET", "/_cluster/settings", None).await;
    assert_eq!(at(&settings, "persistent.indices.breaker.request.limit").as_str(), Some("-1"), "the setting reads as written");
    let (_, stats) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers.request", None).await;
    // A quarter of the node's budget by default.
    assert_eq!(at(&stats, "nodes.*.breakers.request.limit_size_in_bytes").as_i64(), Some(1 << 20));
}

#[tokio::test]
async fn one_tenants_kept_results_leave_room_for_anothers_aggregation() {
    let node = search_es::breaker::MemoryBudget::new(4 << 20);
    let a = esql_logs(Some(node.clone()), &[(search_es::breaker::REQUEST_MAX_LIMIT, "-1")]).await;
    call(&a, "PUT", "/_cluster/settings", Some(br#"{"persistent":{"indices.breaker.request.limit":"-1"}}"#)).await;
    let b = ids_cluster("tenant-b", &node).await;
    // A keeps async results until the node refuses it, as Elasticsearch's parent breaker, in
    // A's own numbers; alone, it still leaves an eighth of the node.
    let keep = br#"{"query":"FROM logs | KEEP message | LIMIT 1000","keep_on_completion":true}"#;
    let (mut ids, mut refused) = (Vec::new(), None);
    for _ in 0..60 {
        let (s, v) = call(&a, "POST", "/_query/async", Some(keep)).await;
        if s != 200 {
            refused = Some((s, v));
            break;
        }
        ids.push(at(&v, "id").as_str().unwrap().to_string());
    }
    let (s, v) = refused.expect("the node refuses A before 60 results");
    parent_refusal(s, &v);
    assert!(node.used() <= (4 << 20) - (4 << 20) / 8, "A leaves an eighth: {}", node.used());
    // B's small aggregation runs in what is left...
    let (s, v) = call(&b, "POST", "/ids/_search", Some(br#"{"size":0,"aggs":{"c":{"terms":{"field":"cat"}}}}"#)).await;
    assert_eq!(s, 200, "{v:?}");
    // ...and a large one is refused in B's own numbers, never the node's.
    let (s, v) = call(&b, "POST", "/ids/_search", Some(TERMS_IDS)).await;
    let cause = parent_refusal(s, &v);
    assert_eq!(at(cause, "bytes_limit").as_i64(), Some(1 << 30), "B's own limit, not the node's free memory: {v:?}");
    // Deleting A's results gives their memory back.
    for id in ids {
        assert_eq!(call(&a, "DELETE", &format!("/_query/async/{id}"), None).await.0, 200);
    }
    assert_eq!(node.used(), 0);
}

/// `(status, body, warnings)` of an ES|QL query, the implicit limit's warning left out.
async fn esql_with_warnings(c: &Cluster, query: &str) -> (u16, Value, Vec<String>) {
    let mut r = EsRequest::new("POST", "/_query");
    r.headers.push(("content-type".into(), "application/json".into()));
    r.body = Value::Obj([("query".to_string(), Value::from(query))].into_iter().collect()).to_json().into_bytes().into();
    let resp = search_es::handle(c, r).await;
    let warnings = resp.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("warning")).filter_map(|(_, v)| v.split_once('"').and_then(|(_, rest)| rest.rsplit_once('"')).map(|(m, _)| m.to_string())).filter(|w| !w.contains("No limit defined")).collect();
    (resp.status, parse(&resp.body).ok().flatten().unwrap_or(Value::Null), warnings)
}

#[tokio::test]
async fn esql_builders_stop_at_1mib_like_elasticsearch() {
    let c = Cluster::open(ClusterConfig::new("builders"), Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/cc", Some(br#"{"mappings":{"properties":{"f":{"type":"keyword"}}}}"#)).await;
    call(&c, "POST", "/cc/_doc?refresh=true", Some(br#"{"f":"x"}"#)).await;
    let all = parse(include_bytes!("fixtures/breakers.json")).unwrap().unwrap();
    // CONCAT past 1 MiB fails the query; REPLACE past it is null with Elasticsearch's warnings.
    let concat = all.get("esql_concat_over_1mib").unwrap();
    let (s, v, _) = esql_with_warnings(&c, at(concat, "2").as_str().unwrap()).await;
    assert_eq!((s as i64, v), (at(concat, "0").as_i64().unwrap(), at(concat, "1").clone()));
    let replace = all.get("esql_replace_over_1mib").unwrap();
    let (s, v, warnings) = esql_with_warnings(&c, at(replace, "2").as_str().unwrap()).await;
    assert_eq!(s as i64, at(replace, "0").as_i64().unwrap());
    assert_eq!(at(&v, "values"), at(replace, "1.values"));
    let warnings_of = |captured: &Value| -> Vec<String> {
        match at(captured, "1.warnings") {
            Value::Arr(a) => a.iter().map(|w| w.as_str().unwrap().to_string()).collect(),
            _ => Vec::new(),
        }
    };
    assert_eq!(warnings, warnings_of(replace));
    // REPLACE stops as it builds: an empty pattern and a 1 MB replacement would be ~10^12 bytes.
    let empty = all.get("esql_replace_empty_pattern").unwrap();
    let (s, v, warnings) = esql_with_warnings(&c, at(empty, "2").as_str().unwrap()).await;
    assert_eq!((s as i64, at(&v, "values")), (at(empty, "0").as_i64().unwrap(), at(empty, "1.values")));
    assert_eq!(warnings, warnings_of(empty));
    // A 1 MB delimiter between 20,001 values: refused before anything is built (Elasticsearch's
    // breaker refuses these; roll's builders stop at 1 MiB).
    for (f, what) in [("MV_CONCAT(m, d)", "strings"), ("MV_ZIP(m, m, d)", "multi-values")] {
        let q = format!("FROM cc | EVAL m = SPLIT(REPEAT(CONCAT(f, \",\"), 20000), \",\"), d = REPEAT(f, 1000000) | EVAL b = {f} | KEEP b");
        let (s, v, warnings) = esql_with_warnings(&c, &q).await;
        assert_eq!((s, at(&v, "values").to_json()), (200, "[[null]]".to_string()), "{f}: {v:?}");
        assert!(warnings.iter().any(|w| w.ends_with(&format!("java.lang.IllegalArgumentException: Creating {what} with more than [1048576] bytes is not supported"))), "{f}: {warnings:?}");
    }
    let (_, stats) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers.request", None).await;
    assert_eq!(at(&stats, "nodes.*.breakers.request.estimated_size_in_bytes").as_i64(), Some(0));
}

#[tokio::test]
async fn esql_eval_output_is_charged_as_each_row_is_built() {
    let c = esql_logs(None, &[]).await;
    call(&c, "PUT", "/_cluster/settings", Some(br#"{"persistent":{"indices.breaker.request.limit":"1mb"}}"#)).await;
    // Each row grows by about 10 KiB, a page by about 10 MiB: charged row by row, the refusal
    // comes within one settling step past the limit, never with the whole page at once.
    let q = br#"{"query":"FROM logs | EVAL a = REPEAT(message, 60) | KEEP a | LIMIT 10000"}"#;
    let (s, v) = call(&c, "POST", "/_query", Some(q)).await;
    assert_eq!((s, at(&v, "error.type").as_str()), (429, Some("circuit_breaking_exception")), "{v:?}");
    let over = at(&v, "error.bytes_wanted").as_i64().unwrap() - at(&v, "error.bytes_limit").as_i64().unwrap();
    assert!(over < 256 << 10, "charged per row, not per page: {over} bytes past the limit at once");
    let (_, stats) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers.request", None).await;
    assert_eq!(at(&stats, "nodes.*.breakers.request.estimated_size_in_bytes").as_i64(), Some(0));
}

/// A remote that answers every `STATS` part with `groups` groups, each holding one quantile state
/// of a single centroid weighing 20,000: a few bytes to send, a merging digest to decode.
struct InflatedRemote {
    groups: usize,
}

#[async_trait::async_trait]
impl search_es::remote::links::Links for InflatedRemote {
    fn target(&self, _address: &str) -> Option<String> {
        Some("far".into())
    }

    async fn may_link(&self, _local: &str, _target: &str) -> bool {
        true
    }

    async fn has_credentials(&self, _local: &str, _alias: &str) -> bool {
        true
    }

    async fn send(&self, _local: &str, _alias: &str, _target: &str, req: EsRequest) -> Result<search_es::rest::EsResponse, search_es::error::EsError> {
        let body = if req.uri.contains("_field_caps") {
            r#"{"indices":["logs"],"fields":{"host":{"keyword":{"type":"keyword","metadata_field":false,"searchable":true,"aggregatable":true}},"latency":{"double":{"type":"double","metadata_field":false,"searchable":true,"aggregatable":true}}}}"#.to_string()
        } else {
            let one = 1.0f64.to_bits();
            let groups: Vec<String> = (0..self.groups).map(|i| format!(r#"[["h{i}"],[["q",[["{one}",20000]]]]]"#)).collect();
            format!(r#"{{"__roll_esql_part":{{"shards":1,"enrich":[],"columns":[["host","keyword"],["latency","double"]],"groups":[{}]}}}}"#, groups.join(","))
        };
        Ok(search_es::rest::EsResponse { status: 200, headers: vec![("content-type".into(), "application/json".into())], body: body.into(), head: false, stream: None })
    }
}

#[tokio::test]
async fn a_remotes_states_are_charged_as_decoded() {
    let mut cfg = ClusterConfig::new("near");
    cfg.links = Some(Arc::new(InflatedRemote { groups: 200 }));
    let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
    let (s, v) = call(&c, "PUT", "/_cluster/settings", Some(br#"{"persistent":{"cluster.remote.far.seeds":["far"],"cluster.remote.far.skip_unavailable":false,"indices.breaker.request.limit":"5mb"}}"#)).await;
    assert_eq!(s, 200, "{v:?}");
    // About 14 KB of answer; decoded, 200 digests of about 133 KB each.
    let (s, v) = call(&c, "POST", "/_query", Some(br#"{"query":"FROM far:logs | STATS m = MEDIAN(latency) BY host"}"#)).await;
    assert_eq!((s, at(&v, "error.type").as_str()), (429, Some("circuit_breaking_exception")), "{v:?}");
    assert!(at(&v, "error.reason").as_str().unwrap().starts_with("[request] Data too large, data for [<remote_cluster_response>]"), "{v:?}");
    let (_, stats) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers.request", None).await;
    assert_eq!(at(&stats, "nodes.*.breakers.request.estimated_size_in_bytes").as_i64(), Some(0));
}

#[tokio::test]
async fn bulk_documents_prepared_ahead_are_charged_and_never_fail_the_request() {
    // Room for some of the request's prepared documents, not all of them.
    let node = search_es::breaker::MemoryBudget::new(256 << 10);
    let mut cfg = ClusterConfig::new("bulk-ahead");
    cfg.request_memory = Some(node.clone());
    let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/docs", Some(br#"{"mappings":{"properties":{"title":{"type":"text"},"tag":{"type":"keyword"},"n":{"type":"long"}}}}"#)).await;
    let mut body = String::new();
    for i in 0..2048 {
        body += &format!("{{\"index\":{{\"_index\":\"docs\",\"_id\":\"{i}\"}}}}\n{{\"title\":\"a title of document {i}\",\"tag\":\"t{}\",\"n\":{i}}}\n", i % 7);
    }
    let (s, v) = call(&c, "POST", "/_bulk?refresh=true", Some(body.as_bytes())).await;
    assert_eq!((s, at(&v, "errors").as_bool()), (200, Some(false)), "{v:?}");
    let (_, n) = call(&c, "GET", "/docs/_count", None).await;
    assert_eq!(at(&n, "count").as_i64(), Some(2048));
    let (_, stats) = call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers", None).await;
    assert_eq!(at(&stats, "nodes.*.breakers.request.estimated_size_in_bytes").as_i64(), Some(0), "{stats:?}");
    assert_eq!(at(&stats, "nodes.*.breakers.request.tripped").as_i64(), Some(0), "{stats:?}");
    assert_eq!(at(&stats, "nodes.*.breakers.parent.tripped").as_i64(), Some(0), "{stats:?}");
    assert_eq!(node.used(), 0);
}

/// Two clusters on one node share its cache budget: what fits is cached, outside the `request`
/// breaker; what doesn't fit is answered uncached; together they never hold more than the
/// budget, and `_cache/clear` gives it all back.
#[tokio::test]
async fn clusters_share_the_nodes_cache_budget() {
    let caches = search_es::breaker::MemoryBudget::new(32 << 10);
    let mut clusters = Vec::new();
    for (name, keys) in [("small", 20), ("large", 2000)] {
        let mut cfg = ClusterConfig::new(name);
        cfg.cache_memory = Some(caches.clone());
        let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
        call(&c, "PUT", "/r", Some(br#"{"mappings":{"properties":{"k":{"type":"keyword"}}}}"#)).await;
        let mut bulk = String::new();
        for i in 0..keys {
            bulk.push_str(&format!("{{\"index\":{{}}}}\n{{\"k\":\"k{i}\"}}\n"));
        }
        assert_eq!(call(&c, "POST", "/r/_bulk?refresh=true", Some(bulk.as_bytes())).await.0, 200);
        clusters.push((c, keys));
    }
    // (the request breaker's bytes, the cache's bytes, its hits, the limit node stats show)
    async fn held(c: &Cluster) -> (Option<i64>, Option<i64>, Option<i64>, Option<i64>) {
        let (_, stats) = call(c, "GET", "/_nodes/stats/breaker,indices?filter_path=nodes.*.breakers.request,nodes.*.indices.request_cache", None).await;
        let (_, idx) = call(c, "GET", "/r/_stats/request_cache", None).await;
        (
            at(&stats, "nodes.*.breakers.request.estimated_size_in_bytes").as_i64(),
            at(&idx, "_all.total.request_cache.memory_size_in_bytes").as_i64(),
            at(&idx, "_all.total.request_cache.hit_count").as_i64(),
            at(&stats, "nodes.*.indices.request_cache.limit_size_in_bytes").as_i64(),
        )
    }
    let mut answers = Vec::new();
    for (c, keys) in &clusters {
        let agg = format!(r#"{{"size":0,"aggs":{{"k":{{"terms":{{"field":"k","size":{keys}}}}}}}}}"#);
        for _ in 0..2 {
            let (s, v) = call(c, "POST", "/r/_search", Some(agg.as_bytes())).await;
            assert_eq!(s, 200, "{v:?}");
            assert_eq!(at(&v, "aggregations.k.buckets").as_array().map(Vec::len), Some(*keys as usize));
            assert!(caches.used() <= 32 << 10, "{}", caches.used());
        }
        answers.push(held(c).await);
    }
    let (small, large) = (answers[0], answers[1]);
    assert_eq!((small.0, small.2, small.3), (Some(0), Some(1), Some(32 << 10)), "cached, outside the request breaker: {small:?}");
    assert!(small.1.unwrap_or(0) > 0, "{small:?}");
    assert_eq!((large.0, large.1, large.2), (Some(0), Some(0), Some(0)), "too large for the node's cache budget: answered uncached: {large:?}");
    assert_eq!(caches.used(), small.1.unwrap() as u64);
    for (c, _) in &clusters {
        assert_eq!(call(c, "POST", "/r/_cache/clear", None).await.0, 200);
    }
    assert_eq!(caches.used(), 0);
}

/// The refusal of a search or its reduce, by the cluster's own `request` limit.
fn request_refusal(s: u16, v: &Value) {
    let cause = if at(v, "error.type").as_str() == Some("circuit_breaking_exception") { at(v, "error") } else { at(v, "error.caused_by") };
    assert_eq!((s, at(cause, "type").as_str()), (429, Some("circuit_breaking_exception")), "{v:?}");
    assert!(at(cause, "reason").as_str().unwrap().starts_with("[request] Data too large, data for ["), "{v:?}");
}

#[tokio::test]
async fn answers_are_charged_while_they_are_built() {
    let c = Cluster::open(ClusterConfig::new("answers"), Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/docs", Some(br#"{"settings":{"number_of_shards":1},"mappings":{"dynamic":false,"properties":{"n":{"type":"integer"}}}}"#)).await;
    let text = "a".repeat(200 << 10);
    for n in 0..100 {
        let (s, v) = call(&c, "PUT", &format!("/docs/_doc/{n}"), Some(format!(r#"{{"n":{n},"text":"{text}"}}"#).as_bytes())).await;
        assert_eq!(s, 201, "{v:?}");
    }
    call(&c, "POST", "/docs/_refresh", None).await;
    call(&c, "PUT", "/_cluster/settings", Some(br#"{"persistent":{"indices.breaker.request.limit":"6mb"}}"#)).await;
    let used = async || at(&call(&c, "GET", "/_nodes/stats/breaker?filter_path=nodes.*.breakers.request", None).await.1, "nodes.*.breakers.request.estimated_size_in_bytes").as_i64();

    // Hits: a page that fits (built here and on several threads), and one that doesn't.
    for (size, source, fits) in [(10, true, true), (100, false, true), (100, true, false), (50, true, false)] {
        let (s, v) = call(&c, "POST", "/docs/_search", Some(format!(r#"{{"size":{size},"_source":{source}}}"#).as_bytes())).await;
        match fits {
            true => assert_eq!((s, at(&v, "hits.hits").as_array().map(Vec::len)), (200, Some(size)), "{size}"),
            false => request_refusal(s, &v),
        }
        assert_eq!(used().await, Some(0));
    }
    // `_msearch` keeps what its searches hold: each answer is under a MiB, all of them aren't.
    let line = "{\"index\":\"docs\"}\n{\"size\":3}\n";
    assert_eq!(call(&c, "POST", "/_msearch", Some(line.as_bytes())).await.0, 200);
    let (s, v) = call(&c, "POST", "/_msearch", Some(line.repeat(11).as_bytes())).await;
    request_refusal(s, &v);
    // Documents.
    let ids = |n: usize| format!(r#"{{"ids":[{}]}}"#, (0..n).map(|i| format!("\"{i}\"")).collect::<Vec<_>>().join(","));
    let (s, v) = call(&c, "POST", "/docs/_mget", Some(ids(10).as_bytes())).await;
    assert_eq!((s, at(&v, "docs").as_array().map(Vec::len)), (200, Some(10)));
    let (s, v) = call(&c, "POST", "/docs/_mget", Some(ids(50).as_bytes())).await;
    request_refusal(s, &v);
    // Buckets, with what each prints.
    let aggs = |note: usize| format!(r#"{{"size":0,"aggs":{{"n":{{"terms":{{"field":"n","size":100}},"aggs":{{"m":{{"max":{{"field":"n"}},"meta":{{"note":"{}"}}}}}}}}}}}}"#, "a".repeat(note));
    let (s, v) = call(&c, "POST", "/docs/_search", Some(aggs(1000).as_bytes())).await;
    assert_eq!((s, at(&v, "aggregations.n.buckets").as_array().map(Vec::len)), (200, Some(100)), "{v:?}");
    assert_eq!(used().await, Some(0));
}

#[tokio::test]
async fn an_aggregations_printed_texts_have_a_longest_length() {
    let c = Cluster::open(ClusterConfig::new("texts"), Arc::new(MemoryStore::new())).await.unwrap();
    call(&c, "PUT", "/docs", Some(br#"{"mappings":{"properties":{"n":{"type":"integer"}}}}"#)).await;
    call(&c, "POST", "/docs/_doc?refresh=true", Some(br#"{"n":1}"#)).await;
    for (length, status) in [(4096, 200), (4097, 400)] {
        let t = format!("0{}", "a".repeat(length - 1));
        for body in [
            format!(r#"{{"max":{{"field":"n","format":"{t}"}}}}"#),
            format!(r#"{{"range":{{"field":"n","ranges":[{{"key":"{t}","from":0}}]}}}}"#),
        ] {
            let kind = body[..12].to_string();
            let (s, v) = call(&c, "POST", "/docs/_search", Some(format!(r#"{{"size":0,"aggs":{{"a":{body}}}}}"#).as_bytes())).await;
            assert_eq!(s, status, "{kind} {length}");
            if status == 400 {
                assert_eq!(at(&v, "error.type").as_str(), Some("illegal_argument_exception"), "{kind}");
            }
        }
    }
}
