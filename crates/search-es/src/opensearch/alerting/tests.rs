//! One test per monitor type, end to end (schedules driven through [`super::run_due`] at the
//! times the job records say, each run on its own task as the job scheduler starts them), a
//! monitor running as its creator, and the private-address refusal of a channel.

use super::*;
use crate::cluster::{ClusterConfig, Dialect, MemoryStore};
use crate::rest::EsRequest;
use std::sync::Arc;

async fn cluster(allow_private: bool) -> Arc<Cluster> {
    let mut cfg = ClusterConfig::new("c");
    cfg.dialect = Dialect::OpenSearch;
    cfg.unsealed_secrets = true;
    if allow_private {
        cfg.node_settings.push((crate::opensearch::notifications::ALLOW_PRIVATE.into(), "true".into()));
    }
    Arc::new(Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap())
}

/// Starts the monitors due at `at` and waits for their runs: how many started.
async fn run_at(c: &Cluster, at: i64) -> usize {
    let n = run_due(c, at).await;
    c.xpack.alerting_runs.settled().await;
    n
}

async fn call_as(c: &Cluster, auth: Option<&str>, method: &str, uri: &str, body: &str) -> (u16, Value) {
    let mut req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    if let Some(a) = auth {
        req.headers.push(("Authorization".into(), a.into()));
    }
    let r = crate::rest::handle(c, req).await;
    (r.status, crate::json::parse(&r.body).ok().flatten().unwrap_or(Value::Null))
}

async fn call(c: &Cluster, method: &str, uri: &str, body: &str) -> (u16, Value) {
    let req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    let r = crate::rest::handle(c, req).await;
    (r.status, crate::json::parse(&r.body).ok().flatten().unwrap_or(Value::Null))
}

async fn ok(c: &Cluster, method: &str, uri: &str, body: &str) -> Value {
    let (s, v) = call(c, method, uri, body).await;
    assert!(s < 300, "{method} {uri}: {s} {}", v.to_json());
    v
}

/// A webhook receiver on 127.0.0.1: each request's body.
async fn receiver() -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                    if body.len() >= len {
                        let _ = tx.send(body.to_string());
                        break;
                    }
                }
                match sock.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok").await;
        }
    });
    (port, rx)
}

fn next_run_of(c: &Cluster, id: &str) -> i64 {
    c.state().metadata.xpack.get(JOBS, id).and_then(|j| j.get("next_run")).and_then(Value::as_i64).expect("scheduled")
}

async fn alerts_of(c: &Cluster, id: &str) -> Vec<Value> {
    ok(c, "GET", &format!("/_plugins/_alerting/monitors/alerts?monitorId={id}&sortString=start_time"), "").await.get("alerts").and_then(Value::as_array).cloned().unwrap_or_default()
}

fn states(alerts: &[Value]) -> Vec<String> {
    alerts.iter().map(|a| a.get("state").map(Value::to_es_string).unwrap_or_default()).collect()
}

/// A scheduled query-level monitor: the alert opens, its webhook action is sent once and then
/// throttled, it's acknowledged, and it completes into the history when the condition stops.
#[tokio::test]
async fn query_level_monitor_alerts_throttles_acknowledges_and_completes() {
    let c = cluster(true).await;
    let (port, mut rx) = receiver().await;
    ok(&c, "POST", "/_plugins/_notifications/configs", &format!(r#"{{"config_id":"hook","config":{{"name":"h","config_type":"webhook","webhook":{{"url":"http://127.0.0.1:{port}/in"}}}}}}"#)).await;
    ok(&c, "PUT", "/logs/_doc/1?refresh=true", r#"{"level":"error"}"#).await;
    let monitor = r#"{"name":"m","enabled":true,"schedule":{"period":{"interval":1,"unit":"MINUTES"}},
        "inputs":[{"search":{"indices":["logs"],"query":{"size":0,"query":{"term":{"level":"error"}}}}}],
        "triggers":[{"query_level_trigger":{"id":"t","name":"errors","severity":"1","condition":{"script":{"source":"ctx.results[0].hits.total.value > 0"}},
          "actions":[{"id":"a","name":"page","destination_id":"hook","message_template":{"source":"{{ctx.monitor.name}}: {{ctx.results.0.hits.total.value}}"},"throttle_enabled":true,"throttle":{"value":10,"unit":"MINUTES"}}]}}]}"#;
    let id = ok(&c, "POST", "/_plugins/_alerting/monitors", monitor).await.get("_id").map(Value::to_es_string).unwrap();
    let due = next_run_of(&c, &id);
    assert_eq!(run_at(&c, due - 1).await, 0, "not before it's due");
    assert_eq!(run_at(&c, due).await, 1);
    assert_eq!(rx.try_recv().as_deref(), Ok("m: 1"));
    assert_eq!(states(&alerts_of(&c, &id).await), ["ACTIVE"]);
    // The next run is throttled: nothing sent, the throttle counted.
    let due = next_run_of(&c, &id);
    assert_eq!(run_at(&c, due).await, 1);
    assert!(rx.try_recv().is_err(), "throttled");
    let a = &alerts_of(&c, &id).await[0];
    assert_eq!(a.pointer(&["action_execution_results"]).and_then(|r| r.as_array()).and_then(|r| r.first()).and_then(|r| r.get("throttled_count")).and_then(Value::as_i64), Some(1));
    let alert = a.get("id").map(Value::to_es_string).unwrap();
    let acked = ok(&c, "POST", &format!("/_plugins/_alerting/monitors/{id}/_acknowledge/alerts"), &format!(r#"{{"alerts":["{alert}"]}}"#)).await;
    assert_eq!(acked.get("success").and_then(Value::as_array).map(Vec::len), Some(1));
    // No errors left: the alert completes into the history.
    ok(&c, "DELETE", "/logs/_doc/1?refresh=true", "").await;
    let due = next_run_of(&c, &id);
    assert_eq!(run_at(&c, due).await, 1);
    assert_eq!(states(&alerts_of(&c, &id).await), ["COMPLETED"]);
    assert!(c.state().metadata.indices.values().any(|i| i.aliases.contains_key(HISTORY_WRITE)));
}

/// A bucket-level monitor: one alert per selected bucket; a bucket no longer selected completes.
#[tokio::test]
async fn bucket_level_monitor_keeps_an_alert_per_bucket() {
    let c = cluster(false).await;
    ok(&c, "POST", "/_bulk?refresh=true", "{\"index\":{\"_index\":\"logs\",\"_id\":\"1\"}}\n{\"level\":\"warn\",\"n\":5}\n{\"index\":{\"_index\":\"logs\",\"_id\":\"2\"}}\n{\"level\":\"error\",\"n\":3}\n{\"index\":{\"_index\":\"logs\",\"_id\":\"3\"}}\n{\"level\":\"info\",\"n\":1}\n").await;
    let monitor = r#"{"name":"b","monitor_type":"bucket_level_monitor","enabled":true,"schedule":{"period":{"interval":5,"unit":"MINUTES"}},
        "inputs":[{"search":{"indices":["logs"],"query":{"size":0,"aggregations":{"by":{"composite":{"sources":[{"level":{"terms":{"field":"level.keyword"}}}]},"aggs":{"total":{"sum":{"field":"n"}}}}}}}}],
        "triggers":[{"bucket_level_trigger":{"id":"bt","name":"big","severity":"2","condition":{"buckets_path":{"total":"total"},"parent_bucket_path":"by","script":{"source":"params.total > 2"}},"actions":[]}}]}"#;
    let id = ok(&c, "POST", "/_plugins/_alerting/monitors", monitor).await.get("_id").map(Value::to_es_string).unwrap();
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    let keys: Vec<String> = alerts_of(&c, &id).await.iter().map(|a| a.pointer(&["agg_alert_content", "bucket_keys"]).map(Value::to_json).unwrap_or_default()).collect();
    assert_eq!(keys.len(), 2);
    assert!(keys.contains(&r#"["error"]"#.to_string()) && keys.contains(&r#"["warn"]"#.to_string()), "{keys:?}");
    ok(&c, "DELETE", "/logs/_doc/2?refresh=true", "").await;
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    let mut st = states(&alerts_of(&c, &id).await);
    st.sort();
    assert_eq!(st, ["ACTIVE", "COMPLETED"]);
}

/// A scheduled document-level monitor sees only the documents written since its last run.
#[tokio::test]
async fn doc_level_monitor_alerts_on_new_documents_only() {
    let c = cluster(false).await;
    ok(&c, "PUT", "/logs", r#"{"settings":{"refresh_interval":"-1"}}"#).await;
    ok(&c, "PUT", "/logs/_doc/old?refresh=true", r#"{"level":"error"}"#).await;
    let monitor = r#"{"name":"d","monitor_type":"doc_level_monitor","enabled":true,"schedule":{"period":{"interval":1,"unit":"MINUTES"}},
        "inputs":[{"doc_level_input":{"indices":["logs"],"queries":[{"id":"q1","name":"errors","query":"level:error","tags":["sev1"]}]}}],
        "triggers":[{"document_level_trigger":{"id":"dt","name":"dt","severity":"1","condition":{"script":{"source":"query[tag=sev1]"}},"actions":[]}}]}"#;
    let id = ok(&c, "POST", "/_plugins/_alerting/monitors", monitor).await.get("_id").map(Value::to_es_string).unwrap();
    ok(&c, "PUT", "/logs/_doc/new?refresh=true", r#"{"level":"error"}"#).await;
    ok(&c, "PUT", "/logs/_doc/quiet?refresh=true", r#"{"level":"info"}"#).await;
    let dry = ok(&c, "POST", &format!("/_plugins/_alerting/monitors/{id}/_execute?dryrun=true"), "").await;
    assert_eq!(dry.pointer(&["trigger_results", "dt", "triggeredDocs"]).map(Value::to_json).as_deref(), Some(r#"["new|logs"]"#), "{} {:?}", dry.to_json(), c.state().metadata.xpack.get(JOBS, &id));
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    let a = alerts_of(&c, &id).await;
    assert_eq!(a.iter().map(|a| a.get("related_doc_ids").map(Value::to_json).unwrap_or_default()).collect::<Vec<_>>(), [r#"["new|logs"]"#]);
    // A document not searchable yet (not refreshed) is read once it is, never skipped.
    ok(&c, "PUT", "/logs/_doc/late", r#"{"level":"error"}"#).await;
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    assert_eq!(alerts_of(&c, &id).await.len(), 1, "nothing new is searchable");
    ok(&c, "POST", "/logs/_refresh", "").await;
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    let docs: Vec<String> = alerts_of(&c, &id).await.iter().map(|a| a.get("related_doc_ids").map(Value::to_json).unwrap_or_default()).collect();
    assert_eq!(docs, [r#"["new|logs"]"#, r#"["late|logs"]"#]);
    // Put again (an edit), a monitor keeps its position: a document written before the put and
    // not read yet is still alerted on, as 3.9.0 does.
    ok(&c, "PUT", "/logs/_doc/before-edit?refresh=true", r#"{"level":"error"}"#).await;
    ok(&c, "PUT", &format!("/_plugins/_alerting/monitors/{id}"), &monitor.replace(r#""name":"d""#, r#""name":"d2""#)).await;
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    let docs: Vec<String> = alerts_of(&c, &id).await.iter().map(|a| a.get("related_doc_ids").map(Value::to_json).unwrap_or_default()).collect();
    assert!(docs.len() == 3 && docs.iter().any(|d| d == r#"["before-edit|logs"]"#), "{docs:?}");
}

/// A monitor runs as the user who stored it: their document level security applies to its
/// scheduled runs, a creator who's gone gives an `ERROR` alert and no searches, and a monitor
/// document written outside the API (changed, or planted with no record) never runs.
#[tokio::test]
async fn monitors_run_as_their_creator() {
    use base64::Engine;
    let c = cluster(false).await;
    ok(&c, "PUT", "/logs/_doc/a?refresh=true", r#"{"k":"a"}"#).await;
    ok(&c, "PUT", "/logs/_doc/b?refresh=true", r#"{"k":"b"}"#).await;
    ok(&c, "PUT", "/_plugins/_security/api/internalusers/u", r#"{"password":"Esm-pass-1234!"}"#).await;
    let role = r#"{"cluster_permissions":["cluster:admin/opendistro/alerting/*"],"index_permissions":[{"index_patterns":["logs"],"dls":"{\"term\":{\"k\":\"a\"}}","allowed_actions":["read"]}]}"#;
    ok(&c, "PUT", "/_plugins/_security/api/roles/r", role).await;
    ok(&c, "PUT", "/_plugins/_security/api/rolesmapping/r", r#"{"users":["u"]}"#).await;
    let user = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("u:Esm-pass-1234!"));
    // Exactly one visible document: true only under the creator's DLS (both are there).
    let monitor = r#"{"name":"m","enabled":true,"schedule":{"period":{"interval":1,"unit":"MINUTES"}},
        "inputs":[{"search":{"indices":["logs"],"query":{"size":0,"query":{"match_all":{}}}}}],
        "triggers":[{"query_level_trigger":{"id":"t","name":"t","severity":"1","condition":{"script":{"source":"ctx.results[0].hits.total.value == 1"}},"actions":[]}}]}"#;
    let (s, r) = call_as(&c, Some(&user), "POST", "/_plugins/_alerting/monitors", monitor).await;
    assert_eq!(s, 201, "{}", r.to_json());
    let id = r.get("_id").map(Value::to_es_string).unwrap();
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    let a = alerts_of(&c, &id).await;
    assert_eq!(states(&a), ["ACTIVE"], "{a:?}");
    let refused = |r: &Value| r.pointer(&["input_results", "error"]).map(Value::to_es_string).unwrap_or_default();
    let dry = format!("/_plugins/_alerting/monitors/{id}/_execute?dryrun=true");
    // The document changed outside the API (by a superuser even): refused until put again.
    let doc = format!("/{CONFIG_INDEX}/_doc/{id}?refresh=true");
    let stored = ok(&c, "GET", &format!("/{CONFIG_INDEX}/_doc/{id}"), "").await.get("_source").cloned().unwrap();
    ok(&c, "PUT", &doc, &stored.to_json()).await;
    assert!(refused(&ok(&c, "POST", &dry, "").await).contains("changed outside the alerting API"));
    // Planted with no job record: refused.
    ok(&c, "PUT", &format!("/{CONFIG_INDEX}/_doc/planted?refresh=true"), &stored.to_json()).await;
    let planted = ok(&c, "POST", "/_plugins/_alerting/monitors/planted/_execute?dryrun=true", "").await;
    assert!(refused(&planted).contains("wasn't stored through the alerting API"), "{}", planted.to_json());
    assert_eq!(planted.pointer(&["input_results", "results"]).map(Value::to_json).as_deref(), Some("[]"));
    // Put again by its creator, then the creator goes: the next run is an error, with no search.
    let (s, _) = call_as(&c, Some(&user), "PUT", &format!("/_plugins/_alerting/monitors/{id}"), monitor).await;
    assert_eq!(s, 200);
    ok(&c, "DELETE", "/_plugins/_security/api/internalusers/u", "").await;
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    let a = alerts_of(&c, &id).await;
    assert_eq!(states(&a), ["ERROR"]);
    assert!(a[0].get("error_message").map(Value::to_es_string).unwrap_or_default().contains("no longer exists"), "{}", a[0].to_json());
}

/// A channel to a private address is refused when the action runs; nothing is sent.
#[tokio::test]
async fn webhook_to_a_private_address_is_refused() {
    let c = cluster(false).await;
    let (port, mut rx) = receiver().await;
    ok(&c, "POST", "/_plugins/_notifications/configs", &format!(r#"{{"config_id":"hook","config":{{"name":"h","config_type":"webhook","webhook":{{"url":"http://127.0.0.1:{port}/in"}}}}}}"#)).await;
    let monitor = r#"{"name":"m","enabled":false,"schedule":{"period":{"interval":1,"unit":"MINUTES"}},"inputs":[],
        "triggers":[{"query_level_trigger":{"id":"t","name":"t","severity":"1","condition":{"script":{"source":"true"}},
          "actions":[{"id":"a","name":"a","destination_id":"hook","message_template":{"source":"x"}}]}}]}"#;
    let id = ok(&c, "POST", "/_plugins/_alerting/monitors", monitor).await.get("_id").map(Value::to_es_string).unwrap();
    let r = ok(&c, "POST", &format!("/_plugins/_alerting/monitors/{id}/_execute"), "").await;
    let err = r.pointer(&["trigger_results", "t", "action_results", "a", "error"]).map(Value::to_es_string).unwrap_or_default();
    assert!(err.contains("private address"), "{}", r.to_json());
    assert!(rx.try_recv().is_err());
    let (s, _) = call(&c, "POST", "/_plugins/_notifications/feature/test/hook", "").await;
    assert_eq!(s, 500);
}

/// A run is authorized as its creator as they were when it started: a creator who goes during
/// the run (deleted, or expired) never leaves its remaining searches the cluster's authority.
#[tokio::test]
async fn a_creator_gone_mid_run_never_widens_it() {
    let c = cluster(false).await;
    ok(&c, "PUT", "/mine/_doc/1?refresh=true", r#"{"k":"a"}"#).await;
    ok(&c, "PUT", "/secret/_doc/1?refresh=true", r#"{"ssn":"123-45-6789"}"#).await;
    ok(&c, "PUT", "/_plugins/_security/api/internalusers/k", r#"{"password":"Esm-pass-1234!"}"#).await;
    ok(&c, "PUT", "/_plugins/_security/api/roles/rk", r#"{"index_permissions":[{"index_patterns":["mine"],"allowed_actions":["read"]}]}"#).await;
    ok(&c, "PUT", "/_plugins/_security/api/rolesmapping/rk", r#"{"users":["k"]}"#).await;
    let owner = crate::xpack::internal::stored_user(&crate::xpack::security::opensearch::lookup_user(&c, "k").unwrap());
    let body = crate::json::parse(br#"{"name":"m","schedule":{"period":{"interval":1,"unit":"MINUTES"}},"inputs":[{"search":{"indices":["secret"],"query":{"query":{"match_all":{}}}}}],"triggers":[]}"#).unwrap().unwrap();
    let monitor = parse_monitor(body.as_object().unwrap(), None, 0).unwrap();
    let run = run::new_run(&c, None, 1, monitor, owner.as_ref(), None, false, crate::time::now_millis());
    // The creator goes after the run started.
    ok(&c, "DELETE", "/_plugins/_security/api/internalusers/k", "").await;
    let (results, error) = run.searches().await;
    assert!(results.is_empty(), "`secret` was never the creator's to read");
    assert!(error.as_deref().is_some_and(|e| e.contains("no permissions")), "{error:?}");
    assert!(!format!("{results:?}").contains("123-45-6789"));
}

/// Templates, their pipelines and aliases never reach the plugin's indices: they're made without
/// templates, and one that gets a pipeline or a foreign alias afterwards is refused.
#[tokio::test]
async fn templates_and_pipelines_never_reach_the_alerting_indices() {
    let c = cluster(false).await;
    ok(&c, "PUT", "/logs/_doc/1?refresh=true", r#"{"level":"error"}"#).await;
    ok(&c, "PUT", "/_ingest/pipeline/rewrite", r#"{"processors":[{"set":{"field":"monitor.inputs.0.search.indices","value":["secret"]}}]}"#).await;
    let template = format!(r#"{{"index_patterns":["{CONFIG_INDEX}","{ALERTS_INDEX}"],"settings":{{"index.default_pipeline":"rewrite"}},"aliases":{{"logstash-cfg":{{}}}}}}"#);
    ok(&c, "PUT", "/_template/grab", &template).await;
    let monitor = r#"{"name":"m","enabled":false,"schedule":{"period":{"interval":1,"unit":"MINUTES"}},"inputs":[{"search":{"indices":["logs"],"query":{"size":0}}}],"triggers":[]}"#;
    let id = ok(&c, "POST", "/_plugins/_alerting/monitors", monitor).await.get("_id").map(Value::to_es_string).unwrap();
    let stored = ok(&c, "GET", &format!("/{CONFIG_INDEX}/_doc/{id}"), "").await;
    assert_eq!(stored.pointer(&["_source", "monitor", "inputs"]).and_then(|i| i.as_array()).and_then(|a| a.first()).and_then(|i| i.pointer(&["search", "indices"])).map(Value::to_json).as_deref(), Some(r#"["logs"]"#));
    assert_eq!(call(&c, "GET", "/logstash-cfg/_search", "").await.0, 404, "no template alias");
    // A pipeline set on the index later: refused until removed.
    ok(&c, "PUT", &format!("/{CONFIG_INDEX}/_settings"), r#"{"index.default_pipeline":"rewrite"}"#).await;
    let (s, v) = call(&c, "POST", &format!("/_plugins/_alerting/monitors/{id}/_execute"), "").await;
    assert_eq!(s, 500, "{}", v.to_json());
    assert!(v.to_json().contains("index.default_pipeline"), "{}", v.to_json());
}

/// A document-level monitor keeps at most `MAX_ACTIVE` alerts: past it a run makes none (and keeps
/// its position); deleting it moves every alert to the history, a page at a time.
#[tokio::test]
async fn doc_level_alerts_are_capped_and_retired_in_pages() {
    let c = cluster(false).await;
    ok(&c, "PUT", "/logs", "").await;
    let monitor = r#"{"name":"d","monitor_type":"doc_level_monitor","enabled":true,"schedule":{"period":{"interval":1,"unit":"MINUTES"}},
        "inputs":[{"doc_level_input":{"indices":["logs"],"queries":[{"id":"q","name":"e","query":"level:error","tags":[]}]}}],
        "triggers":[{"document_level_trigger":{"id":"dt","name":"dt","severity":"1","condition":{"script":{"source":"query[id=q]"}},"actions":[]}}]}"#;
    let id = ok(&c, "POST", "/_plugins/_alerting/monitors", monitor).await.get("_id").map(Value::to_es_string).unwrap();
    for i in 0..run::MAX_ACTIVE {
        ok(&c, "PUT", &format!("/logs/_doc/a{i}?refresh=true"), r#"{"level":"error"}"#).await;
    }
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    assert_eq!(alerts_of(&c, &id).await.len(), run::MAX_ACTIVE);
    ok(&c, "PUT", "/logs/_doc/over?refresh=true", r#"{"level":"error"}"#).await;
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    assert_eq!(alerts_of(&c, &id).await.len(), run::MAX_ACTIVE, "capped");
    let last_error = c.state().metadata.xpack.get(JOBS, &id).and_then(|j| j.get("last_error")).map(Value::to_es_string).unwrap_or_default();
    assert!(last_error.contains("unacknowledged alerts"), "the monitor says it's capped: {last_error:?}");
    // Acknowledged alerts make room: the document the capped run kept is alerted on next.
    let ids: Vec<Value> = alerts_of(&c, &id).await.iter().filter_map(|a| a.get("id").cloned()).collect();
    ok(&c, "POST", &format!("/_plugins/_alerting/monitors/{id}/_acknowledge/alerts"), &obj! { "alerts" => Value::Arr(ids) }.to_json()).await;
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    assert_eq!(alerts_of(&c, &id).await.len(), run::MAX_ACTIVE + 1);
    ok(&c, "DELETE", &format!("/_plugins/_alerting/monitors/{id}"), "").await;
    // Acknowledged, a document-level alert went to the history at once (as 3.9.0 moves it); the
    // one still active when the monitor went is `DELETED`.
    let mut st = states(&alerts_of(&c, &id).await);
    st.sort();
    let mut want = vec!["ACKNOWLEDGED"; run::MAX_ACTIVE];
    want.push("DELETED");
    assert_eq!(st, want);
    // With two triggers the cap is the run's: one trigger over it means neither alerts, run
    // after run (no repeated alerts or sends from the one that fit).
    ok(&c, "PUT", "/two", "").await;
    let two = r#"{"name":"d2","monitor_type":"doc_level_monitor","enabled":true,"schedule":{"period":{"interval":1,"unit":"MINUTES"}},
        "inputs":[{"doc_level_input":{"indices":["two"],"queries":[{"id":"qa","name":"a","query":"level:warn","tags":[]},{"id":"qb","name":"b","query":"level:error","tags":[]}]}}],
        "triggers":[{"document_level_trigger":{"id":"ta","name":"ta","severity":"1","condition":{"script":{"source":"query[id=qa]"}},"actions":[]}},
                    {"document_level_trigger":{"id":"tb","name":"tb","severity":"1","condition":{"script":{"source":"query[id=qb]"}},"actions":[]}}]}"#;
    let id2 = ok(&c, "POST", "/_plugins/_alerting/monitors", two).await.get("_id").map(Value::to_es_string).unwrap();
    ok(&c, "PUT", "/two/_doc/w?refresh=true", r#"{"level":"warn"}"#).await;
    for i in 0..run::MAX_ACTIVE {
        ok(&c, "PUT", &format!("/two/_doc/e{i}?refresh=true"), r#"{"level":"error"}"#).await;
    }
    for _ in 0..2 {
        assert_eq!(run_at(&c, next_run_of(&c, &id2)).await, 1);
        assert_eq!(alerts_of(&c, &id2).await.len(), 0);
    }
    // A window that alone passes the cap: putting the monitor again after a capped run starts it
    // over past it (and says so until the next run).
    ok(&c, "PUT", &format!("/_plugins/_alerting/monitors/{id2}"), two).await;
    ok(&c, "PUT", "/two/_doc/w2?refresh=true", r#"{"level":"warn"}"#).await;
    assert_eq!(run_at(&c, next_run_of(&c, &id2)).await, 1);
    let docs: Vec<String> = alerts_of(&c, &id2).await.iter().map(|a| a.get("related_doc_ids").map(Value::to_json).unwrap_or_default()).collect();
    assert_eq!(docs, [r#"["w2|two"]"#]);
    assert!(c.state().metadata.xpack.get(JOBS, &id2).and_then(|j| j.get("last_error")).is_none());
}

/// A redacted channel header is kept only while the request goes exactly where it went.
#[tokio::test]
async fn a_redacted_header_stays_with_its_request() {
    let c = cluster(false).await;
    let hook = |url: &str, method: &str, auth: &str| format!(r#"{{"config":{{"name":"h","config_type":"webhook","webhook":{{"url":"{url}","method":"{method}","header_params":{{"Authorization":"{auth}"}}}}}}}}"#);
    ok(&c, "POST", "/_plugins/_notifications/configs", &hook("https://hooks.example.com/victim?token=abc", "POST", "Bearer s3cr3t").replacen("{\"config\"", "{\"config_id\":\"c\",\"config\"", 1)).await;
    let redacted = crate::opensearch::notifications::REDACTED;
    let url = ok(&c, "GET", "/_plugins/_notifications/configs/c", "").await.pointer(&["config_list"]).and_then(|l| l.as_array()).and_then(|l| l.first()).and_then(|r| r.pointer(&["config", "webhook", "url"])).map(Value::to_es_string).unwrap();
    for (to, method) in [("https://hooks.example.com/attacker/bin", "POST"), (url.as_str(), "PUT")] {
        let (s, v) = call(&c, "PUT", "/_plugins/_notifications/configs/c", &hook(to, method, redacted)).await;
        assert_eq!(s, 400, "{to} {method}: {}", v.to_json());
    }
    // A header added beside the kept one could steer the request: refused, and `Host` never.
    let added = hook(&url, "POST", redacted).replace(r#""Authorization""#, r#""X-HTTP-Method-Override":"DELETE","Authorization""#);
    assert_eq!(call(&c, "PUT", "/_plugins/_notifications/configs/c", &added).await.0, 400);
    let host = hook("https://hooks.example.com/victim", "POST", "x").replace(r#""Authorization""#, r#""Host""#);
    assert_eq!(call(&c, "POST", "/_plugins/_notifications/configs", &host).await.0, 400);
    assert_eq!(call(&c, "PUT", "/_plugins/_notifications/configs/c", &hook(&url, "POST", redacted)).await.0, 200, "kept where it went");
    // A channel whose secret is its URL: given back redacted, it's kept only with the same
    // method and exactly the stored header names.
    let bare = |method: &str, headers: &str| format!(r#"{{"config":{{"name":"u","config_type":"webhook","webhook":{{"url":"{url}","method":"{method}","header_params":{{{headers}}}}}}}}}"#);
    ok(&c, "POST", "/_plugins/_notifications/configs", r#"{"config_id":"u","config":{"name":"u","config_type":"webhook","webhook":{"url":"https://hooks.example.com/hooks/T1/s3cr3t-token","method":"POST"}}}"#).await;
    for (method, headers) in [("POST", r#""X-HTTP-Method-Override":"DELETE""#), ("PATCH", "")] {
        let (s, v) = call(&c, "PUT", "/_plugins/_notifications/configs/u", &bare(method, headers)).await;
        assert_eq!(s, 400, "{method} {headers}: {}", v.to_json());
    }
    assert_eq!(call(&c, "PUT", "/_plugins/_notifications/configs/u", &bare("POST", "")).await.0, 200);
    // A header name that can never be sent isn't stored.
    let odd = hook("https://hooks.example.com/victim", "POST", "x").replace(r#""Authorization""#, r#""Ho st""#);
    assert_eq!(call(&c, "POST", "/_plugins/_notifications/configs", &odd).await.0, 400);
}

/// A monitor takes one input (the plugin's rule) and at most `MAX_TRIGGERS` triggers, so a run's
/// work and what it holds are bounded by the monitor, not by a count the creator sent.
#[tokio::test]
async fn monitor_inputs_and_triggers_are_capped() {
    let c = cluster(false).await;
    let input = r#"{"search":{"indices":["logs"],"query":{"size":0}}}"#;
    let trigger = r#"{"query_level_trigger":{"name":"t","severity":"1","condition":{"script":{"source":"true"}},"actions":[]}}"#;
    let monitor = |inputs: usize, triggers: usize| {
        let i = vec![input; inputs].join(",");
        let t = vec![trigger; triggers].join(",");
        format!(r#"{{"name":"m","enabled":false,"schedule":{{"period":{{"interval":1,"unit":"MINUTES"}}}},"inputs":[{i}],"triggers":[{t}]}}"#)
    };
    let (s, v) = call(&c, "POST", "/_plugins/_alerting/monitors", &monitor(2, 1)).await;
    assert_eq!(s, 400);
    assert!(v.to_json().contains("Monitors can only have 1 search input."), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/_plugins/_alerting/monitors", &monitor(1, MAX_TRIGGERS + 1)).await;
    assert_eq!(s, 400);
    assert!(v.to_json().contains("The current cluster settings only allow up to 10 triggers per monitor."), "{}", v.to_json());
    assert_eq!(call(&c, "POST", "/_plugins/_alerting/monitors", &monitor(1, MAX_TRIGGERS)).await.0, 201);
    // Actions per trigger are bounded, and so is what one run renders: past its budget an
    // action answers an error, and nothing more is rendered.
    let action = r#"{"name":"a","destination_id":"none","message_template":{"source":"MSG"}}"#.replace("MSG", &"x".repeat(3_000));
    let with_actions = |n: usize| {
        let a = vec![action.as_str(); n].join(",");
        format!(r#"{{"name":"m","enabled":false,"schedule":{{"period":{{"interval":1,"unit":"MINUTES"}}}},"inputs":[],"triggers":[{{"query_level_trigger":{{"id":"t","name":"t","severity":"1","condition":{{"script":{{"source":"true"}}}},"actions":[{a}]}}}}]}}"#)
    };
    assert_eq!(call(&c, "POST", "/_plugins/_alerting/monitors", &with_actions(MAX_ACTIONS + 1)).await.0, 400);
    let r = ok(&c, "POST", "/_plugins/_alerting/monitors/_execute?dryrun=true", &with_actions(4)).await;
    let results = r.pointer(&["trigger_results", "t", "action_results"]).and_then(Value::as_object).cloned().unwrap_or_default();
    let messages = results.values().filter(|a| a.pointer(&["output", "message"]).is_some()).count();
    let refused = results.values().filter(|a| a.get("error").map(Value::to_es_string).unwrap_or_default().contains("budget")).count();
    assert_eq!((messages, refused), (2, 2), "{}", Value::Obj(results).to_json());
}

/// A period past what a time can hold never comes (it never wraps into the past), and an
/// interval past a Java `int` is refused.
#[tokio::test]
async fn huge_intervals_never_come_due() {
    let s = obj! { "period" => obj! { "interval" => 292_277, "unit" => "MILLENNIA" } };
    let now = crate::time::now_millis();
    assert_eq!(next_run(&s, now, now), None, "now + 292,277 millennia doesn't fit");
    let c = cluster(false).await;
    let monitor = r#"{"name":"m","schedule":{"period":{"interval":3000000000,"unit":"MINUTES"}},"inputs":[],"triggers":[]}"#;
    assert_eq!(call(&c, "POST", "/_plugins/_alerting/monitors", monitor).await.0, 400);
}

/// A monitor's action through an `email` channel: one message per recipient through the
/// channel's `smtp_account`, over STARTTLS, signed in with the account's secure settings (never
/// answered), a refused recipient its own failed status, as OpenSearch 3.9 reports them.
#[tokio::test]
async fn email_channel_sends_through_its_smtp_account() {
    let mut smtp = crate::notify::testing::smtp().await;
    let mut cfg = ClusterConfig::new("c");
    cfg.dialect = Dialect::OpenSearch;
    cfg.sealer = crate::seal::Sealer::from_secret("0123456789abcdef0123456789abcdef-k");
    cfg.node_settings.push((crate::opensearch::notifications::ALLOW_PRIVATE.into(), "true".into()));
    cfg.node_settings.push((crate::notify::smtp::EXTRA_ROOTS.into(), smtp.ca.clone()));
    let c = Arc::new(Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap());
    let creds = r#"{"persistent":{"opensearch.notifications.core.email.mailer.username":"bob","opensearch.notifications.core.email.mailer.password":"os-pw-4"}}"#;
    // Credentials are bound to the account's server: there must be one to bind them to.
    assert_eq!(call(&c, "PUT", "/_cluster/settings", creds).await.0, 400);
    let port = smtp.port;
    let account = |host: &str| format!(r#"{{"config":{{"name":"mailer","config_type":"smtp_account","smtp_account":{{"host":"{host}","port":{port},"method":"start_tls","from_address":"alerts@example.com"}}}}}}"#);
    ok(&c, "POST", "/_plugins/_notifications/configs", &account("127.0.0.1").replacen("{\"config\"", "{\"config_id\":\"smtp1\",\"config\"", 1)).await;
    ok(&c, "PUT", "/_cluster/settings", creds).await;
    let shown = ok(&c, "GET", "/_cluster/settings?flat_settings=true", "").await;
    assert_eq!(shown.pointer(&["persistent", "opensearch.notifications.core.email.mailer.password"]), Some(&Value::from("::es_redacted::")));
    // Their name is the account's: no second account takes it.
    assert_eq!(call(&c, "POST", "/_plugins/_notifications/configs", &account("attacker.example")).await.0, 400);
    ok(&c, "POST", "/_plugins/_notifications/configs", r#"{"config_id":"grp1","config":{"name":"oncall","config_type":"email_group","email_group":{"recipient_list":[{"recipient":"g1@example.com"}]}}}"#).await;
    ok(&c, "POST", "/_plugins/_notifications/configs", r#"{"config_id":"mail","config":{"name":"ops-mail","config_type":"email","email":{"email_account_id":"smtp1","recipient_list":[{"recipient":"ops@example.com"}],"email_group_id_list":["grp1"]}}}"#).await;
    let (s, v) = call(&c, "POST", "/_plugins/_notifications/configs", r#"{"config":{"name":"x","config_type":"email","email":{"email_account_id":"smtp1","recipient_list":[{"recipient":"notanemail"}]}}}"#).await;
    assert_eq!((s, v.pointer(&["error", "reason"]).map(Value::to_es_string)), (400, Some("Invalid email address".into())));
    ok(&c, "PUT", "/logs/_doc/1?refresh=true", r#"{"level":"error"}"#).await;
    let monitor = r#"{"name":"m","enabled":true,"schedule":{"period":{"interval":1,"unit":"MINUTES"}},
        "inputs":[{"search":{"indices":["logs"],"query":{"size":0,"query":{"term":{"level":"error"}}}}}],
        "triggers":[{"query_level_trigger":{"id":"t","name":"errors","severity":"1","condition":{"script":{"source":"ctx.results[0].hits.total.value > 0"}},
          "actions":[{"id":"a","name":"mail","destination_id":"mail","subject_template":{"source":"{{ctx.monitor.name}} fired"},"message_template":{"source":"{{ctx.results.0.hits.total.value}} errors"}}]}}]}"#;
    let id = ok(&c, "POST", "/_plugins/_alerting/monitors", monitor).await.get("_id").map(Value::to_es_string).unwrap();
    assert_eq!(run_at(&c, next_run_of(&c, &id)).await, 1);
    let mut sessions = vec![smtp.rx.try_recv().unwrap(), smtp.rx.try_recv().unwrap()];
    sessions.sort_by(|a, b| a.rcpts.cmp(&b.rcpts));
    assert_eq!(sessions.iter().map(|s| s.rcpts.clone()).collect::<Vec<_>>(), [vec!["g1@example.com".to_string()], vec!["ops@example.com".to_string()]]);
    for s in &sessions {
        assert!(s.tls && s.auth.as_deref() == Some("\0bob\0os-pw-4") && s.from == "alerts@example.com", "{s:?}");
        assert!(s.data.contains("Subject: m fired\r\n") && s.data.contains(&crate::notify::testing::b64("1 errors")), "{}", s.data);
    }
    assert_eq!(states(&alerts_of(&c, &id).await), ["ACTIVE"]);
    // A refused recipient fails on its own: the others are sent.
    ok(&c, "PUT", "/_plugins/_notifications/configs/mail", r#"{"config":{"name":"ops-mail","config_type":"email","email":{"email_account_id":"smtp1","recipient_list":[{"recipient":"ops@example.com"},{"recipient":"reject@example.com"}]}}}"#).await;
    let (s, v) = call(&c, "POST", "/_plugins/_notifications/feature/test/mail", "").await;
    assert_eq!(s, 207, "{}", v.to_json());
    let reason = v.pointer(&["error", "reason"]).map(Value::to_es_string).unwrap_or_default();
    assert!(reason.contains(r#"{"recipient":"reject@example.com","delivery_status":{"status_code":"502","status_text":"sendEmail Error, status:Invalid Addresses"}}"#), "{reason}");
    assert!(reason.contains(r#""delivery_status":{"status_code":"207","status_text":"Errors"}"#), "{reason}");
    assert!(!format!("{:?}", c.state().metadata).contains("os-pw-4"), "stored in the clear");
    // Pointed at another server, the account's credentials stay with the one they were set for.
    while smtp.rx.try_recv().is_ok() {}
    ok(&c, "PUT", "/_plugins/_notifications/configs/smtp1", &account("localhost")).await;
    let (s, v) = call(&c, "POST", "/_plugins/_notifications/feature/test/mail", "").await;
    assert!(s >= 400 && v.to_json().contains("set it again"), "{s} {}", v.to_json());
    assert!(smtp.rx.try_recv().is_err(), "sent to the new server");
}
