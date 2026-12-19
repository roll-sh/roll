//! The document level security invariant (docs/search/dls-invariant.md): what a restriction on
//! an index can read is changed only by a caller that reads every document of the index.
//!
//! One check keeps it, where the cluster state is committed (`Cluster::update`,
//! `xpack::security::invariant`). These tests go down the inventory of what changes index
//! metadata: each path once by a caller under a document restriction, who holds every
//! privilege there is and is refused by the invariant alone, and once by the same caller
//! without the restriction. A document's new fields are the one thing such a caller adds to a
//! mapping, and only fields that change nothing already there. Then the two things that keep the inventory honest: the state is
//! committed in one place, and work a request hands to another task is still its callers'.

use base64::Engine;
use search_es::json::{Value, parse};
use search_es::{Cluster, EsRequest};

fn basic(user: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{user}-password-1")))
}

async fn call(c: &Cluster, method: &str, uri: &str, body: &str, user: Option<&str>) -> (u16, Value) {
    let mut req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    if let Some(u) = user {
        req.headers.push(("Authorization".into(), basic(u)));
    }
    let r = search_es::handle(c, req).await;
    (r.status, parse(&r.body).ok().flatten().unwrap_or(Value::Null))
}

async fn set_up(c: &Cluster, steps: &[(&str, &str, &str)]) {
    for (m, u, b) in steps {
        let (s, v) = call(c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
}

const MATCH_ALL: &str = r#"{"query":{"match_all":{}}}"#;
/// The restriction of every restricted caller here: the documents not flagged.
const NOT_FLAGGED: &str = r#"{"bool":{"must_not":{"term":{"flag":"yes"}}}}"#;
const MAPPINGS: &str = r#"{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"},"flag":{"type":"keyword"},"class":{"type":"text"},"kind":{"type":"constant_keyword"},"attrs":{"type":"passthrough","priority":10,"properties":{"hidden":{"type":"keyword"}}},"res":{"type":"passthrough","priority":20,"dynamic":true}}}"#;
const DOC_A: &str = r#"{"@timestamp":"2026-01-01T00:00:00Z","tenant":"a","note":"a-only","flag":"no","class":"open"}"#;
const DOC_B: &str = r#"{"@timestamp":"2026-01-01T00:00:01Z","tenant":"b","note":"b-only","flag":"yes","class":"Secret"}"#;

/// `inv*`'s three callers. `invr` holds every cluster and index privilege and reads under the
/// restriction, so nothing but the invariant refuses it. `invo` is the same without the
/// query: the operator. `invs` reads under the restriction and writes by an entry of its own
/// (an update under a restricted entry is refused before it runs).
async fn cluster() -> Cluster {
    let c = Cluster::in_memory("inv").await;
    set_up(&c, &[
        ("PUT", "/_security/role/invr", &format!(r#"{{"cluster":["all"],"indices":[{{"names":["inv*"],"privileges":["all"],"query":{NOT_FLAGGED}}}]}}"#)),
        ("PUT", "/_security/user/invr", r#"{"password":"invr-password-1","roles":["invr"]}"#),
        ("PUT", "/_security/role/invo", r#"{"cluster":["all"],"indices":[{"names":["inv*"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/user/invo", r#"{"password":"invo-password-1","roles":["invo"]}"#),
        ("PUT", "/_security/role/invs", &format!(r#"{{"indices":[{{"names":["inv*"],"privileges":["write","auto_configure"]}},{{"names":["inv*"],"privileges":["read"],"query":{NOT_FLAGGED}}}]}}"#)),
        ("PUT", "/_security/user/invs", r#"{"password":"invs-password-1","roles":["invs"]}"#),
        ("PUT", "/_ingest/pipeline/inv-moves", r#"{"processors":[{"set":{"field":"res.hidden","value":"no"}}]}"#),
        ("PUT", "/_ingest/pipeline/inv-flags", r#"{"processors":[{"set":{"field":"flag","value":"no"}}]}"#),
        ("PUT", "/inv-src", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"},"flag":{"type":"keyword"},"res":{"properties":{"hidden":{"type":"keyword"}}}}}}"#),
        ("PUT", "/inv-src/_doc/r?refresh=true", r#"{"tenant":"a","note":"r-only","flag":"no","res":{"hidden":"no"}}"#),
    ])
    .await;
    c
}

/// A fresh index with the two documents.
async fn index(c: &Cluster, name: &str) {
    set_up(c, &[("PUT", &format!("/{name}"), &format!(r#"{{"mappings":{MAPPINGS}}}"#)), ("PUT", &format!("/{name}/_doc/a?refresh=true"), DOC_A), ("PUT", &format!("/{name}/_doc/b?refresh=true"), DOC_B)]).await;
}

fn fingerprint(c: &Cluster, index: &str) -> String {
    search_es::xpack::security::invariant::fingerprint(&c.state(), index)
}

/// What the restricted reader sees of `index`.
async fn seen(c: &Cluster, index: &str) -> String {
    assert!(call(c, "POST", &format!("/{index}/_refresh"), "", None).await.0 < 300);
    let (s, v) = call(c, "POST", &format!("/{index}/_search"), MATCH_ALL, Some("invr")).await;
    let t = v.to_json();
    let mut notes: Vec<&str> = ["a-only", "b-only", "w-only", "r-only"].into_iter().filter(|n| t.contains(n)).collect();
    notes.sort_unstable();
    format!("{s} {}", notes.join(","))
}

/// A path that changes index metadata: a request, with `{i}` the index it is tried on.
struct Path {
    what: &'static str,
    method: &'static str,
    uri: &'static str,
    body: &'static str,
    /// What the owner does to the index first (a closed index, a write block).
    first: &'static [(&'static str, &'static str, &'static str)],
    /// The caller under the restriction: `invr`, or `invs` for an update.
    by: &'static str,
}

const fn path(what: &'static str, method: &'static str, uri: &'static str, body: &'static str) -> Path {
    Path { what, method, uri, body, first: &[], by: "invr" }
}

/// A document with a field the index doesn't map, which takes no name: a writer's to add.
const ADDS_A_FIELD: &str = r#"{"tenant":"a","note":"w-only","flag":"no","brand_new":"x"}"#;
/// A document whose new field takes a name: `res` outranks `attrs`, so `res.hidden` would be
/// what `hidden` reads, for every reader of the index.
const MOVES_A_NAME: &str = r#"{"tenant":"a","note":"w-only","flag":"no","res":{"hidden":"no"}}"#;

/// Every way to change what restrictions on an index can read, by API: each is refused for
/// the caller under a restriction, leaves the index's fingerprint and the reader's view as
/// they were, and goes through for the operator.
fn moving_paths() -> Vec<Path> {
    vec![
        // The mapping, by its API.
        path("a mapping update that adds a field", "PUT", "/{i}/_mapping", r#"{"properties":{"extra":{"type":"keyword"}}}"#),
        path("a mapping update that adds a runtime field", "PUT", "/{i}/_mapping", r#"{"runtime":{"flag2":{"type":"keyword","script":{"source":"emit('no')"}}}}"#),
        path("a mapping update that shadows the restriction's field with a runtime field", "PUT", "/{i}/_mapping", r#"{"runtime":{"flag":{"type":"keyword","script":{"source":"emit('no')"}}}}"#),
        path("a mapping update that changes a mapped field", "PUT", "/{i}/_mapping", r#"{"properties":{"flag":{"type":"keyword","ignore_above":1}}}"#),
        path("a mapping update that sets a search analyzer", "PUT", "/{i}/_mapping", r#"{"properties":{"class":{"type":"text","search_analyzer":"whitespace"}}}"#),
        path("a mapping update that adds a multi-field", "PUT", "/{i}/_mapping", r#"{"properties":{"flag":{"type":"keyword","fields":{"raw":{"type":"keyword"}}}}}"#),
        path("a mapping update that copies into a mapped field", "PUT", "/{i}/_mapping", r#"{"properties":{"fresh":{"type":"keyword","copy_to":"flag"}}}"#),
        path("a mapping update that adds a dynamic template", "PUT", "/{i}/_mapping", r#"{"dynamic_templates":[{"s":{"match_mapping_type":"string","mapping":{"type":"keyword","ignore_above":1}}}]}"#),
        path("a mapping update that turns dynamic mapping off", "PUT", "/{i}/_mapping", r#"{"dynamic":false}"#),
        path("a mapping update that adds a field over a pass-through leaf's name", "PUT", "/{i}/_mapping", r#"{"properties":{"hidden":{"type":"keyword"}}}"#),
        path("a mapping update that adds an empty pass-through object", "PUT", "/{i}/_mapping", r#"{"properties":{"zz":{"type":"passthrough","priority":30}}}"#),
        path("a mapping update that adds a field alias", "PUT", "/{i}/_mapping", r#"{"properties":{"marked":{"type":"alias","path":"tenant"}}}"#),
        // The settings a query or a document's indexing reads.
        path("the default field", "PUT", "/{i}/_settings", r#"{"index.query.default_field":"nope"}"#),
        Path { first: &[("POST", "/{i}/_close", "")], ..path("query_string's lenient, on a closed index", "PUT", "/{i}/_settings", r#"{"index.query_string.lenient":true}"#) },
        path("a default pipeline", "PUT", "/{i}/_settings", r#"{"index.default_pipeline":"inv-flags"}"#),
        path("a final pipeline", "PUT", "/{i}/_settings", r#"{"index.final_pipeline":"inv-flags"}"#),
        path("a lifecycle policy", "PUT", "/{i}/_settings", r#"{"index.lifecycle.name":"inv-policy"}"#),
        path("the field limit", "PUT", "/{i}/_settings", r#"{"index.mapping.total_fields.limit":2000}"#),
        path("the terms limit", "PUT", "/{i}/_settings", r#"{"index.max_terms_count":10}"#),
        path("analysis, reopening the index", "PUT", "/{i}/_settings?reopen=true", r#"{"analysis":{"analyzer":{"default_search":{"type":"stop","stopwords":["secret"]}}}}"#),
        Path { first: &[("POST", "/{i}/_close", "")], ..path("analysis on a closed index", "PUT", "/{i}/_settings", r#"{"analysis":{"analyzer":{"default_search":{"type":"stop","stopwords":["secret"]}}}}"#) },
        // A document that maps more than a new field, by every route a document comes in: one
        // whose new field takes a name another field answers to, and one that changes a
        // mapped field.
        path("a document whose new field takes a name", "PUT", "/{i}/_doc/w", MOVES_A_NAME),
        path("a create whose new field takes a name", "PUT", "/{i}/_create/w", MOVES_A_NAME),
        path("the same with an id of roll's own", "POST", "/{i}/_doc", MOVES_A_NAME),
        path("a document whose pipeline adds such a field", "PUT", "/{i}/_doc/w?pipeline=inv-moves", r#"{"tenant":"a","note":"w-only","flag":"no"}"#),
        path("a document that gives a constant_keyword its value", "PUT", "/{i}/_doc/w", r#"{"tenant":"a","note":"w-only","flag":"no","kind":"x"}"#),
        Path { by: "invs", ..path("an update whose document adds such a field", "POST", "/{i}/_update/a", r#"{"doc":{"res":{"hidden":"no"}}}"#) },
        Path { by: "invs", ..path("an upsert with such a field", "POST", "/{i}/_update/w", r#"{"doc":{"tenant":"a","note":"w-only","flag":"no","res":{"hidden":"no"}},"doc_as_upsert":true}"#) },
        Path { by: "invs", ..path("a scripted update that adds such a field", "POST", "/{i}/_update/a", r#"{"script":{"source":"ctx._source.res = ['hidden':'no']"}}"#) },
        // Whole indices made another way than the templates make them.
        path("a create with mappings of its own", "PUT", "/{i}-made", r#"{"mappings":{"properties":{"flag":{"type":"keyword","ignore_above":1}}}}"#),
        path("a create with a setting a query reads", "PUT", "/{i}-made", r#"{"settings":{"index.query.default_field":"nope"}}"#),
        path("a create with analysis of its own", "PUT", "/{i}-made", r#"{"settings":{"analysis":{"analyzer":{"default_search":{"type":"stop","stopwords":["secret"]}}}}}"#),
        path("a create with an alias of its own", "PUT", "/{i}-made", r#"{"aliases":{"{i}-fresh-alias":{}}}"#),
        path("an index made from another's mapping", "POST", "/_create_from/{i}/{i}-made", ""),
        Path { first: &[("PUT", "/{i}/_settings", r#"{"index.blocks.write":true}"#)], ..path("a clone", "PUT", "/{i}/_clone/{i}-made", "") },
        // Aliases.
        path("an alias with a filter", "PUT", "/{i}/_alias/{i}-al", r#"{"filter":{"term":{"tenant":"a"}}}"#),
        path("an alias by the aliases API", "POST", "/_aliases", r#"{"actions":[{"add":{"index":"{i}","alias":"{i}-al"}}]}"#),
    ]
}

/// What is every index's at once: the templates the next index is made from, the pipelines
/// that rewrite documents, stored scripts, synonym sets, query rules, cluster settings. A
/// caller with a role query on any index changes none; `undo` is how the operator's goes away.
fn everywhere_paths() -> Vec<(Path, Option<(&'static str, &'static str)>)> {
    vec![
        (path("an index template", "PUT", "/_index_template/inv-t-{i}", r#"{"index_patterns":["other-{i}-*"],"priority":900,"template":{"mappings":{"properties":{"extra":{"type":"keyword"}}}}}"#), None),
        (path("a component template", "PUT", "/_component_template/inv-c-{i}", r#"{"template":{"mappings":{"properties":{"extra":{"type":"keyword"}}}}}"#), None),
        (path("a legacy template", "PUT", "/_template/inv-l-{i}", r#"{"index_patterns":["other-l-{i}-*"],"mappings":{"properties":{"extra":{"type":"keyword"}}}}"#), None),
        (path("deleting an index template", "DELETE", "/_index_template/inv-del", ""), None),
        (path("an ingest pipeline", "PUT", "/_ingest/pipeline/inv-flags", r#"{"processors":[{"set":{"field":"flag","value":"maybe"}}]}"#), None),
        (path("deleting an ingest pipeline", "DELETE", "/_ingest/pipeline/inv-moves", ""), None),
        (path("a stored script", "PUT", "/_scripts/inv-script", r#"{"script":{"lang":"painless","source":"doc['flag'].value == 'no'"}}"#), None),
        (path("a synonym set", "PUT", "/_synonyms/inv-syn", r#"{"synonyms_set":[{"id":"s1","synonyms":"open, secret"}]}"#), None),
        (path("a query ruleset", "PUT", "/_query_rules/inv-rules", r#"{"rules":[{"rule_id":"r1","type":"pinned","criteria":[{"type":"always"}],"actions":{"ids":["b"]}}]}"#), None),
        (path("a GeoIP database", "PUT", "/_ingest/ip_location/database/inv-geo", r#"{"name":"GeoIP2-City","maxmind":{"account_id":"1234"}}"#), None),
        (path("a cluster setting", "PUT", "/_cluster/settings", r#"{"persistent":{"search.default_search_timeout":"30s"}}"#), Some(("/_cluster/settings", r#"{"persistent":{"search.default_search_timeout":null}}"#))),
    ]
}

/// What a caller under a restriction still does: none of it is read by a restriction, or it
/// makes an index exactly as its templates do.
fn still_allowed() -> Vec<Path> {
    vec![
        path("a document whose fields are all mapped", "PUT", "/{i}/_doc/w?refresh=true", r#"{"tenant":"a","note":"w-only","flag":"no"}"#),
        path("a delete by query", "POST", "/{i}/_delete_by_query", r#"{"query":{"term":{"note":"w-only"}}}"#),
        path("the refresh interval", "PUT", "/{i}/_settings", r#"{"index.refresh_interval":"5s"}"#),
        path("the number of replicas", "PUT", "/{i}/_settings", r#"{"index.number_of_replicas":0}"#),
        path("a write block", "PUT", "/{i}/_settings", r#"{"index.blocks.write":true}"#),
        path("lifting it", "PUT", "/{i}/_settings", r#"{"index.blocks.write":false}"#),
        path("closing the index", "POST", "/{i}/_close", ""),
        path("opening it", "POST", "/{i}/_open", ""),
        path("a mapping sent again unchanged", "PUT", "/{i}/_mapping", MAPPINGS),
        path("an index its templates alone make", "PUT", "/{i}-plain", ""),
        path("the same with shards and replicas of its choosing", "PUT", "/{i}-shards", r#"{"settings":{"index.number_of_shards":2,"index.number_of_replicas":0}}"#),
        path("deleting an index", "DELETE", "/{i}-plain", ""),
    ]
}

fn refused(v: &(u16, Value)) -> bool {
    let t = v.1.to_json();
    // The invariant's refusal, or an interceptor older than it (an alias request, a resize or
    // an update by a caller under document level security), which refuses before any change.
    (v.0 == 403 && t.contains("document restriction")) || ((v.0 == 400 || v.0 == 403) && (t.contains("document level security") || t.contains("field or document level security")))
}

/// The inventory, row by row.
#[tokio::test]
async fn a_caller_under_a_restriction_moves_nothing_a_restriction_reads() {
    let c = cluster().await;
    let mut wrong = Vec::new();
    for (n, p) in moving_paths().iter().enumerate() {
        let i = format!("inv-m{n}");
        index(&c, &i).await;
        let fill = |s: &str| s.replace("{i}", &i);
        for (m, u, b) in p.first {
            let (s, v) = call(&c, m, &fill(u), &fill(b), None).await;
            assert!(s < 300, "{}: {m} {u}: {s} {}", p.what, v.to_json());
        }
        let before = (fingerprint(&c, &i), c.state().metadata.indices.len());
        let r = call(&c, p.method, &fill(p.uri), &fill(p.body), Some(p.by)).await;
        if !refused(&r) {
            wrong.push(format!("{}, by the restricted caller: {} {}", p.what, r.0, r.1.to_json().chars().take(200).collect::<String>()));
        }
        let after = (fingerprint(&c, &i), c.state().metadata.indices.len());
        if before != after {
            wrong.push(format!("{}: the refused request moved the fingerprint or made an index", p.what));
        }
        // An index its owner closed for the row isn't searched.
        if p.first.iter().all(|(_, u, _)| !u.ends_with("_close")) {
            let saw = seen(&c, &i).await;
            if saw != "200 a-only" {
                wrong.push(format!("{}: the reader sees [{saw}] after it", p.what));
            }
        }
        // The operator: the same request, by the same privileges without the restriction.
        let by = if p.by == "invs" { None } else { Some("invo") };
        let r = call(&c, p.method, &fill(p.uri), &fill(p.body), by).await;
        if r.0 >= 300 {
            wrong.push(format!("{}, by the operator: {} {}", p.what, r.0, r.1.to_json().chars().take(200).collect::<String>()));
        }
    }
    assert!(wrong.is_empty(), "{} rows are wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// The routes that bring many documents in at once, and the ones whose answer isn't the
/// refusal itself: a bulk item, an update by query, a reindex, a data stream.
#[tokio::test]
async fn a_restricted_writers_documents_add_fields_and_nothing_else_by_any_route() {
    let c = cluster().await;
    for i in ["inv-add", "inv-bulk", "inv-byq", "inv-re", "inv-op"] {
        index(&c, i).await;
    }
    // A new field that takes no name is the writer's to add, where the mapping is dynamic:
    // the index's mapping is the operator's, `dynamic` included.
    let before = fingerprint(&c, "inv-add");
    let (s, v) = call(&c, "PUT", "/inv-add/_doc/w", ADDS_A_FIELD, Some("invr")).await;
    assert_eq!(s, 201, "a document with a new field: {}", v.to_json());
    assert_ne!(fingerprint(&c, "inv-add"), before, "the field is mapped");
    assert_eq!(seen(&c, "inv-add").await, "200 a-only,w-only", "after a document with a new field");
    // A bulk item is refused on its own; the item beside it, whose fields are mapped, is written.
    let before = fingerprint(&c, "inv-bulk");
    let lines = format!("{{\"index\":{{\"_index\":\"inv-bulk\",\"_id\":\"w\"}}}}\n{MOVES_A_NAME}\n{{\"index\":{{\"_index\":\"inv-bulk\",\"_id\":\"w2\"}}}}\n{{\"tenant\":\"a\",\"note\":\"w-only\",\"flag\":\"no\"}}\n");
    let (s, v) = call(&c, "POST", "/_bulk", &lines, Some("invr")).await;
    let t = v.to_json();
    assert!(s == 200 && v.get("errors").and_then(Value::as_bool) == Some(true) && t.contains("document restriction") && t.contains(r#""result":"created""#), "a bulk item whose new field takes a name: {s} {t}");
    assert_eq!(fingerprint(&c, "inv-bulk"), before, "a bulk item whose new field takes a name");
    // An update by query whose script adds a field: its items are refused.
    let before = fingerprint(&c, "inv-byq");
    let (s, v) = call(&c, "POST", "/inv-byq/_update_by_query", r#"{"script":{"source":"ctx._source.res = ['hidden':'no']"}}"#, Some("invr")).await;
    assert!(v.to_json().contains("document restriction"), "an update by query that adds such a field: {s} {}", v.to_json());
    assert_eq!(fingerprint(&c, "inv-byq"), before, "an update by query that adds such a field");
    // The same in the background: the task's changes are still its caller's.
    let (s, v) = call(&c, "POST", "/inv-byq/_update_by_query?wait_for_completion=false", r#"{"script":{"source":"ctx._source.res = ['hidden':'no']"}}"#, Some("invr")).await;
    assert!(s < 300, "an update by query in the background: {s} {}", v.to_json());
    let task = v.get("task").and_then(Value::as_str).unwrap_or_default().to_string();
    for _ in 0..200 {
        let (_, v) = call(&c, "GET", &format!("/_tasks/{task}"), "", None).await;
        if v.get("completed").and_then(Value::as_bool) == Some(true) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(fingerprint(&c, "inv-byq"), before, "an update by query in the background");
    // A reindex into the index, from one whose documents hold a field it doesn't map.
    let before = fingerprint(&c, "inv-re");
    let (s, v) = call(&c, "POST", "/_reindex", r#"{"source":{"index":"inv-src"},"dest":{"index":"inv-re"}}"#, Some("invr")).await;
    assert!(v.to_json().contains("document restriction"), "a reindex that adds such a field: {s} {}", v.to_json());
    assert_eq!(fingerprint(&c, "inv-re"), before, "a reindex that adds such a field");
    for i in ["inv-bulk", "inv-byq", "inv-re"] {
        let saw = seen(&c, i).await;
        assert!(saw.starts_with("200 a-only") && !saw.contains("b-only"), "{i}: the reader sees [{saw}]");
    }
    // The operator's bulk, update by query and reindex map the field.
    let (s, v) = call(&c, "POST", "/_bulk", &lines.replace("inv-bulk", "inv-op"), Some("invo")).await;
    assert!(s == 200 && v.get("errors").and_then(Value::as_bool) == Some(false), "the operator's bulk: {s} {}", v.to_json());
    let (s, v) = call(&c, "POST", "/inv-op/_update_by_query", r#"{"script":{"source":"ctx._source.by_query = 'x'"}}"#, Some("invo")).await;
    assert!(s == 200 && !v.to_json().contains("document restriction"), "the operator's update by query: {s} {}", v.to_json());
    let (s, v) = call(&c, "POST", "/_reindex", r#"{"source":{"index":"inv-src"},"dest":{"index":"inv-op"}}"#, Some("invo")).await;
    assert!(s == 200 && !v.to_json().contains("document restriction"), "the operator's reindex: {s} {}", v.to_json());

    // A data stream: the stream and its indices are made as the template makes them, for
    // anyone. Its own mappings, an index moved into it, and a document with a new field are
    // the operator's.
    set_up(&c, &[("PUT", "/_index_template/inv-ds", &format!(r#"{{"index_patterns":["inv-ds-*"],"data_stream":{{}},"priority":500,"template":{{"mappings":{MAPPINGS}}}}}"#))]).await;
    let (s, v) = call(&c, "PUT", "/_data_stream/inv-ds-app", "", Some("invr")).await;
    assert_eq!(s, 200, "a data stream its template makes, by the restricted caller: {}", v.to_json());
    for doc in [DOC_A, DOC_B] {
        assert!(call(&c, "POST", "/inv-ds-app/_doc?refresh=true", doc, None).await.0 < 300);
    }
    let (s, v) = call(&c, "POST", "/inv-ds-app/_doc", r#"{"@timestamp":"2026-01-01T00:00:02Z","tenant":"a","note":"w-only","flag":"no"}"#, Some("invr")).await;
    assert_eq!(s, 201, "a document whose fields are mapped, into the stream: {}", v.to_json());
    let (s, v) = call(&c, "POST", "/inv-ds-app/_rollover", "", Some("invr")).await;
    assert_eq!(s, 200, "a rollover of the stream: {}", v.to_json());
    let backing = c.state().metadata.data_streams["inv-ds-app"].write_index().unwrap_or_default().to_string();
    let before = (fingerprint(&c, &backing), c.state().metadata.data_streams["inv-ds-app"].clone());
    let refusals = [
        ("a document whose new field takes a name, into the stream", "POST", "/inv-ds-app/_doc".to_string(), r#"{"@timestamp":"2026-01-01T00:00:03Z","tenant":"a","note":"w-only","flag":"no","res":{"hidden":"no"}}"#.to_string()),
        ("the stream's own mappings", "PUT", "/_data_stream/inv-ds-app/_mappings".to_string(), r#"{"properties":{"flag":{"type":"keyword","ignore_above":1}}}"#.to_string()),
        ("an index moved into the stream", "POST", "/_data_stream/_modify".to_string(), r#"{"actions":[{"add_backing_index":{"data_stream":"inv-ds-app","index":"inv-bulk"}}]}"#.to_string()),
    ];
    for (what, m, uri, body) in &refusals {
        let r = call(&c, m, uri, body, Some("invr")).await;
        assert!(refused(&r), "{what}, by the restricted caller: {} {}", r.0, r.1.to_json());
        assert!(fingerprint(&c, &backing) == before.0 && c.state().metadata.data_streams["inv-ds-app"] == before.1, "{what}: the refused request changed the stream");
    }
    let saw = seen(&c, "inv-ds-app").await;
    assert!(saw.starts_with("200 a-only") && !saw.contains("b-only"), "the stream: the reader sees [{saw}]");
    for (what, m, uri, body) in &refusals[..2] {
        let (s, v) = call(&c, m, uri, body, Some("invo")).await;
        assert!(s < 300, "{what}, by the operator: {s} {}", v.to_json());
    }

    // A rollover of an alias: with nothing of its own it makes what the templates make and
    // carries the alias; with mappings of its own it is the operator's.
    set_up(&c, &[
        ("PUT", "/_index_template/inv-roll", &format!(r#"{{"index_patterns":["inv-roll-*"],"priority":500,"template":{{"mappings":{MAPPINGS}}}}}"#)),
        ("PUT", "/inv-roll-000001", r#"{"aliases":{"inv-roll":{"is_write_index":true}}}"#),
    ])
    .await;
    let r = call(&c, "POST", "/inv-roll/_rollover", r#"{"mappings":{"properties":{"flag":{"type":"keyword","ignore_above":1}}}}"#, Some("invr")).await;
    assert!(refused(&r), "a rollover with mappings of its own: {} {}", r.0, r.1.to_json());
    assert!(!c.state().metadata.indices.contains_key("inv-roll-000002"), "a refused rollover makes nothing");
    let (s, v) = call(&c, "POST", "/inv-roll/_rollover", "", Some("invr")).await;
    assert!(s == 200 && v.get("rolled_over").and_then(Value::as_bool) == Some(true), "a rollover with nothing of its own: {s} {}", v.to_json());
}

/// What is every index's at once, and what a caller under a restriction still does.
#[tokio::test]
async fn templates_and_pipelines_are_the_operators_and_what_no_restriction_reads_is_anyones() {
    let c = cluster().await;
    set_up(&c, &[("PUT", "/_index_template/inv-del", r#"{"index_patterns":["other-del-*"],"priority":901}"#)]).await;
    index(&c, "inv-e").await;
    let mut wrong = Vec::new();
    for (n, (p, undo)) in everywhere_paths().iter().enumerate() {
        let fill = |s: &str| s.replace("{i}", &n.to_string());
        let before = fingerprint(&c, "inv-e");
        let r = call(&c, p.method, &fill(p.uri), &fill(p.body), Some("invr")).await;
        if !refused(&r) {
            wrong.push(format!("{}, by the restricted caller: {} {}", p.what, r.0, r.1.to_json().chars().take(200).collect::<String>()));
        }
        if fingerprint(&c, "inv-e") != before {
            wrong.push(format!("{}: the refused request moved the fingerprint", p.what));
        }
        let r = call(&c, p.method, &fill(p.uri), &fill(p.body), Some("invo")).await;
        if r.0 >= 300 {
            wrong.push(format!("{}, by the operator: {} {}", p.what, r.0, r.1.to_json().chars().take(200).collect::<String>()));
        } else if fingerprint(&c, "inv-e") == before {
            wrong.push(format!("{}: the operator's change isn't in the fingerprint", p.what));
        }
        if let Some((uri, body)) = undo {
            assert!(call(&c, "PUT", uri, body, None).await.0 < 300);
        }
    }
    let before = fingerprint(&c, "inv-e");
    for p in still_allowed() {
        let fill = |s: &str| s.replace("{i}", "inv-e");
        let (s, v) = call(&c, p.method, &fill(p.uri), &fill(p.body), Some("invr")).await;
        if s >= 300 {
            wrong.push(format!("{}, by the restricted caller: {s} {}", p.what, v.to_json().chars().take(200).collect::<String>()));
        }
    }
    if fingerprint(&c, "inv-e") != before {
        wrong.push("what no restriction reads moved the fingerprint".into());
    }
    let saw = seen(&c, "inv-e").await;
    if saw != "200 a-only" {
        wrong.push(format!("after what a restricted caller may do, the reader sees [{saw}]"));
    }
    assert!(wrong.is_empty(), "{} rows are wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// A caller bounded by a filtered alias (roll's own rule: it reaches the index only through
/// the alias, so the alias's filter is its restriction) is under a restriction on the index a
/// rollover of that alias makes: the new index isn't in the state the bound is read in, so
/// it is reached as the indices that held the alias. Such a caller is under a restriction
/// "somewhere" for what is every index's, too.
#[tokio::test]
async fn an_alias_bounded_caller_rolls_over_to_what_the_templates_make() {
    let c = cluster().await;
    set_up(&c, &[
        ("PUT", "/_index_template/al", &format!(r#"{{"index_patterns":["al-0*"],"priority":500,"template":{{"mappings":{MAPPINGS}}}}}"#)),
        ("PUT", "/al-000001", r#"{"aliases":{"al-view":{"is_write_index":true,"filter":{"term":{"tenant":"a"}}}}}"#),
        // Documents whose fields the template maps, every one: a field a document mapped
        // would be the index's beyond its templates, and its rollover the operator's.
        ("PUT", "/al-000001/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","flag":"no","class":"open"}"#),
        ("PUT", "/al-000001/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","flag":"yes","class":"Secret"}"#),
        ("PUT", "/_security/role/alb", r#"{"cluster":["all"],"indices":[{"names":["al-view"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/user/alb", r#"{"password":"alb-password-1","roles":["alb"]}"#),
    ])
    .await;
    // What the bounded caller sees through the alias: its status, tenant a's, tenant b's.
    async fn view(c: &Cluster) -> (u16, bool, bool) {
        assert!(call(c, "POST", "/al-view/_refresh", "", None).await.0 < 300);
        let (s, v) = call(c, "POST", "/al-view/_search", MATCH_ALL, Some("alb")).await;
        let t = v.to_json();
        (s, t.contains("a-only"), t.contains("b-only") || t.contains("b-new"))
    }
    assert_eq!(view(&c).await, (200, true, false), "the bounded caller before");
    for (what, body) in [
        ("a runtime field", r#"{"mappings":{"runtime":{"tenant":{"type":"keyword","script":{"source":"emit('a')"}}}}}"#),
        ("a field of its own", r#"{"mappings":{"properties":{"extra":{"type":"keyword"}}}}"#),
        ("a default pipeline", r#"{"settings":{"index.default_pipeline":"inv-flags"}}"#),
    ] {
        let r = call(&c, "POST", "/al-view/_rollover", body, Some("alb")).await;
        assert!(refused(&r), "a rollover with {what}, by the alias-bounded caller: {} {}", r.0, r.1.to_json());
        assert!(!c.state().metadata.indices.contains_key("al-000002"), "a refused rollover with {what} makes nothing");
    }
    // What is every index's at once is the operator's for it too.
    let r = call(&c, "PUT", "/_ingest/pipeline/al-mine", r#"{"processors":[{"set":{"field":"tenant","value":"a"}}]}"#, Some("alb")).await;
    assert!(refused(&r), "a pipeline, by the alias-bounded caller: {} {}", r.0, r.1.to_json());
    // With nothing of its own it rolls over, and the alias (its filter with it) goes along.
    let (s, v) = call(&c, "POST", "/al-view/_rollover", "", Some("alb")).await;
    assert!(s == 200 && v.get("rolled_over").and_then(Value::as_bool) == Some(true), "a rollover with nothing of its own: {s} {}", v.to_json());
    assert!(call(&c, "PUT", "/al-view/_doc/b2?refresh=true", r#"{"tenant":"b","note":"b-new","flag":"no"}"#, None).await.0 < 300);
    assert_eq!(view(&c).await, (200, true, false), "the bounded caller after the operator's next document");
}

/// A rollover's caller may name the new index, and the name picks the templates. A caller
/// under a restriction rolls over to a name the templates make as they make the index it
/// takes over from: outside the template's pattern the alias would write to an index with
/// none of the operator's mapping, settings or pipeline. For a caller with a role query and
/// for one bounded by a filtered alias.
#[tokio::test]
async fn a_rollover_to_a_chosen_name_is_made_as_the_index_it_takes_over_from() {
    let c = cluster().await;
    let template = |pattern: &str| format!(r#"{{"index_patterns":["{pattern}"],"priority":500,"template":{{"settings":{{"index.default_pipeline":"inv-flags"}},"mappings":{MAPPINGS}}}}}"#);
    set_up(&c, &[
        ("PUT", "/_index_template/inv-h1", &template("inv-h1-app-*")),
        ("PUT", "/inv-h1-app-000001", r#"{"aliases":{"inv-h1-write":{"is_write_index":true}}}"#),
        ("PUT", "/_index_template/alh", &template("alh-app-*")),
        ("PUT", "/alh-app-000001", r#"{"aliases":{"alh-view":{"is_write_index":true,"filter":{"term":{"tenant":"a"}}}}}"#),
        ("PUT", "/_security/role/albh", r#"{"indices":[{"names":["alh-view"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/user/albh", r#"{"password":"albh-password-1","roles":["albh"]}"#),
    ])
    .await;
    for (who, user, alias, outside, inside) in [
        ("a caller with a role query", "invr", "inv-h1-write", "inv-h1-zz-000002", "inv-h1-app-000002"),
        ("an alias-bounded caller", "albh", "alh-view", "zzh-000002", "alh-app-000002"),
    ] {
        let r = call(&c, "POST", &format!("/{alias}/_rollover/{outside}"), "", Some(user)).await;
        assert!(refused(&r), "{who}: a rollover to a name outside the template's pattern: {} {}", r.0, r.1.to_json());
        assert!(!c.state().metadata.indices.contains_key(outside), "{who}: the refused rollover made nothing");
        let (s, v) = call(&c, "POST", &format!("/{alias}/_rollover/{inside}"), "", Some(user)).await;
        assert!(s == 200 && v.get("rolled_over").and_then(Value::as_bool) == Some(true), "{who}: a rollover to a name inside the pattern: {s} {}", v.to_json());
        let (s, v) = call(&c, "GET", &format!("/{inside}/_settings"), "", None).await;
        assert!(s == 200 && v.to_json().contains("inv-flags"), "{who}: the new index has the template's pipeline: {s} {}", v.to_json());
    }
    // The operator rolls over to any name.
    let (s, v) = call(&c, "POST", "/inv-h1-write/_rollover/inv-h1-zz-000003", "", Some("invo")).await;
    assert_eq!(s, 200, "the operator's rollover to a name outside the pattern: {}", v.to_json());
}

/// The next index is the templates' alone. What the index a rollover takes over from has
/// beyond its templates (a field the operator put on it, one a document mapped, a setting set
/// on it) isn't in the next index, and would be mapped again by whoever writes first. A
/// caller under a restriction doesn't roll such an index over, with or without a body, by an
/// alias or a data stream, at once or by asking for it at the next write; nor does it delete
/// a data stream whose indices the template wouldn't make again as they are.
#[tokio::test]
async fn a_restricted_caller_rolls_over_and_deletes_only_what_the_templates_make_again() {
    let c = cluster().await;
    let hand_put = r#"{"properties":{"by_hand":{"type":"keyword"}}}"#;
    set_up(&c, &[
        ("PUT", "/_index_template/inv-m2", &format!(r#"{{"index_patterns":["inv-m2-0*"],"priority":500,"template":{{"mappings":{MAPPINGS}}}}}"#)),
        ("PUT", "/inv-m2-000001", r#"{"aliases":{"inv-m2":{"is_write_index":true}}}"#),
        ("PUT", "/inv-m2-000001/_mapping", hand_put),
        ("PUT", "/_index_template/inv-m2s", &format!(r#"{{"index_patterns":["inv-m2s-*"],"data_stream":{{}},"priority":500,"template":{{"mappings":{MAPPINGS}}}}}"#)),
        ("PUT", "/_data_stream/inv-m2s-put", ""),
        ("PUT", "/inv-m2s-put/_mapping", hand_put),
        ("PUT", "/_data_stream/inv-m2s-plain", ""),
        ("PUT", "/_data_stream/inv-m2s-lazy", ""),
    ])
    .await;
    let refusals = [
        ("an alias's rollover, of an index with a field put by hand", "POST", "/inv-m2/_rollover"),
        ("a data stream's rollover, the same", "POST", "/inv-m2s-put/_rollover"),
        ("asking a stream to roll over at its next write", "POST", "/inv-m2s-lazy/_rollover?lazy=true"),
        ("deleting a data stream with a field put by hand", "DELETE", "/_data_stream/inv-m2s-put"),
    ];
    let before = (c.state().metadata.indices.len(), c.state().metadata.data_streams.clone());
    for (what, m, uri) in refusals {
        let r = call(&c, m, uri, "", Some("invr")).await;
        assert!(refused(&r), "{what}, by the restricted caller: {} {}", r.0, r.1.to_json());
        assert!(c.state().metadata.indices.len() == before.0 && c.state().metadata.data_streams == before.1, "{what}: the refused request changed something");
    }
    // A stream as its template makes it is the caller's to roll over and to delete.
    for (m, uri) in [("POST", "/inv-m2s-plain/_rollover"), ("DELETE", "/_data_stream/inv-m2s-plain")] {
        let (s, v) = call(&c, m, uri, "", Some("invr")).await;
        assert_eq!(s, 200, "{m} {uri}, a stream its template makes: {}", v.to_json());
    }
    // The operator does each.
    for (what, m, uri) in refusals {
        let (s, v) = call(&c, m, uri, "", Some("invo")).await;
        assert_eq!(s, 200, "{what}, by the operator: {}", v.to_json());
    }
    // An index no template makes at all (its name is a data stream template's now) isn't
    // the caller's to delete either.
    set_up(&c, &[("PUT", "/inv-m2n-old", ""), ("PUT", "/_index_template/inv-m2n", r#"{"index_patterns":["inv-m2n-*"],"data_stream":{},"priority":500}"#)]).await;
    let r = call(&c, "DELETE", "/inv-m2n-old", "", Some("invr")).await;
    assert!(refused(&r), "deleting an index no template makes: {} {}", r.0, r.1.to_json());
    assert!(c.state().metadata.indices.contains_key("inv-m2n-old"));
}

/// A lifecycle's next steps run as the policy's owner, or as the cluster. Whoever moves the
/// step an index is at chooses what they do: a move to the delete phase is a delete. A caller
/// under a restriction moves no step and changes no policy.
#[tokio::test]
async fn a_restricted_caller_moves_no_lifecycle_step() {
    let c = cluster().await;
    set_up(&c, &[
        ("PUT", "/_ilm/policy/inv-p", r#"{"policy":{"phases":{"hot":{"actions":{"set_priority":{"priority":10}}},"delete":{"min_age":"365d","actions":{"delete":{}}}}}}"#),
        ("PUT", "/inv-ilm-1", &format!(r#"{{"settings":{{"index.lifecycle.name":"inv-p"}},"mappings":{MAPPINGS}}}"#)),
        ("PUT", "/inv-ilm-1/_doc/a?refresh=true", DOC_A),
        ("PUT", "/inv-ilm-1/_doc/b?refresh=true", DOC_B),
    ])
    .await;
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    for _ in 0..4 {
        search_es::xpack::ilm_run::run(&c, now()).await;
    }
    let (_, ex) = call(&c, "GET", "/inv-ilm-1/_ilm/explain", "", None).await;
    let at = |k: &str| ex.pointer(&["indices", "inv-ilm-1", k]).map(|v| v.to_es_string()).unwrap_or_default();
    let to_delete = format!(r#"{{"current_step":{{"phase":"{}","action":"{}","name":"{}"}},"next_step":{{"phase":"delete","action":"delete","name":"delete"}}}}"#, at("phase"), at("action"), at("step"));
    let before = fingerprint(&c, "inv-ilm-1");
    for (what, m, uri, body) in [
        ("moving the operator's policy to its delete phase", "POST", "/_ilm/move/inv-ilm-1", to_delete.as_str()),
        ("the same by a phase alone", "POST", "/_ilm/move/inv-ilm-1", r#"{"next_step":{"phase":"delete"}}"#),
        ("changing the policy", "PUT", "/_ilm/policy/inv-p", r#"{"policy":{"phases":{"delete":{"min_age":"0ms","actions":{"delete":{}}}}}}"#),
        ("a policy of its own", "PUT", "/_ilm/policy/inv-mine", r#"{"policy":{"phases":{"delete":{"min_age":"0ms","actions":{"delete":{}}}}}}"#),
    ] {
        let r = call(&c, m, uri, body, Some("invr")).await;
        assert!(refused(&r), "{what}, by the restricted caller: {} {}", r.0, r.1.to_json());
    }
    for _ in 0..4 {
        search_es::xpack::ilm_run::run(&c, now()).await;
    }
    assert!(c.state().metadata.indices.contains_key("inv-ilm-1") && fingerprint(&c, "inv-ilm-1") == before, "the index is where it was");
    assert_eq!(seen(&c, "inv-ilm-1").await, "200 a-only");
    // The operator moves its policy.
    let (s, v) = call(&c, "POST", "/_ilm/move/inv-ilm-1", &to_delete, Some("invo")).await;
    assert_eq!(s, 200, "the operator's move: {}", v.to_json());
}

/// A data stream is made as its template makes it, its lifecycle included, by anyone. The
/// lifecycle is then the operator's to change: the cluster runs it on the stream's indices.
#[tokio::test]
async fn a_data_stream_takes_its_templates_lifecycle_and_keeps_it() {
    let c = cluster().await;
    set_up(&c, &[("PUT", "/_index_template/inv-dl", &format!(r#"{{"index_patterns":["inv-dl-*"],"data_stream":{{}},"priority":500,"template":{{"lifecycle":{{"data_retention":"7d"}},"mappings":{MAPPINGS}}}}}"#))]).await;
    let (s, v) = call(&c, "PUT", "/_data_stream/inv-dl-app", "", Some("invr")).await;
    assert_eq!(s, 200, "a stream whose template has a lifecycle, by the restricted caller: {}", v.to_json());
    let (s, v) = call(&c, "POST", "/inv-dl-first/_doc", r#"{"@timestamp":"2026-01-01T00:00:00Z","tenant":"a","note":"w-only","flag":"no"}"#, Some("invr")).await;
    assert_eq!(s, 201, "the first document into such a stream: {}", v.to_json());
    let before = c.state().metadata.data_streams["inv-dl-app"].clone();
    let r = call(&c, "PUT", "/_data_stream/inv-dl-app/_lifecycle", r#"{"data_retention":"1d"}"#, Some("invr")).await;
    assert!(refused(&r), "the stream's lifecycle, by the restricted caller: {} {}", r.0, r.1.to_json());
    assert!(c.state().metadata.data_streams["inv-dl-app"] == before, "the refused request changed the stream");
    let (s, v) = call(&c, "PUT", "/_data_stream/inv-dl-app/_lifecycle", r#"{"data_retention":"1d"}"#, Some("invo")).await;
    assert_eq!(s, 200, "the stream's lifecycle, by the operator: {}", v.to_json());
}

/// The next index under a deleted index's name is made from the templates, and its first
/// documents map it again. A caller under a restriction deletes an index only when the
/// templates alone make it again as it was; one it made bare is such an index.
#[tokio::test]
async fn a_restricted_caller_deletes_only_what_the_templates_make_again() {
    let c = cluster().await;
    index(&c, "inv-del").await;
    let r = call(&c, "DELETE", "/inv-del", "", Some("invr")).await;
    assert!(refused(&r), "deleting the operator's index: {} {}", r.0, r.1.to_json());
    assert!(c.state().metadata.indices.contains_key("inv-del"), "the refused delete deleted nothing");
    assert_eq!(seen(&c, "inv-del").await, "200 a-only", "the reader after the refused delete");
    for (m, u) in [("PUT", "/inv-del-bare"), ("DELETE", "/inv-del-bare")] {
        let (s, v) = call(&c, m, u, "", Some("invr")).await;
        assert_eq!(s, 200, "{m} {u}, an index the templates alone make: {}", v.to_json());
    }
    assert_eq!(call(&c, "DELETE", "/inv-del", "", Some("invo")).await.0, 200, "the operator's delete");
}

/// A caller is under a restriction on an index when any read a restriction applies to is
/// restricted there: a role whose searches read every document and whose gets are under a
/// query changes nothing either.
#[tokio::test]
async fn a_role_that_restricts_gets_alone_is_under_a_restriction() {
    let c = cluster().await;
    index(&c, "inv-get").await;
    set_up(&c, &[
        ("PUT", "/_security/role/invg", &format!(r#"{{"indices":[{{"names":["inv*"],"privileges":["manage","indices:data/read/search*"]}},{{"names":["inv*"],"privileges":["indices:data/read/get"],"query":{NOT_FLAGGED}}}]}}"#)),
        ("PUT", "/_security/user/invg", r#"{"password":"invg-password-1","roles":["invg"]}"#),
    ])
    .await;
    let before = fingerprint(&c, "inv-get");
    let r = call(&c, "PUT", "/inv-get/_mapping", r#"{"properties":{"extra":{"type":"keyword"}}}"#, Some("invg")).await;
    assert!(refused(&r), "a mapping update by a role whose gets are restricted: {} {}", r.0, r.1.to_json());
    assert_eq!(fingerprint(&c, "inv-get"), before);
}

/// The chain of callers: a change is refused when anyone it is made for is under a
/// restriction. A job's owner is in it when the job changes the state itself, a task the
/// work was handed to carries it, and a request made inside (by another principal, an
/// operator even) adds to it and never replaces it.
#[tokio::test]
async fn a_change_is_made_for_everyone_in_the_chain() {
    use search_es::xpack::security::invariant::{as_owner, carried};
    let c = std::sync::Arc::new(cluster().await);
    index(&c, "inv-chain").await;
    let principal = |user: &str| {
        let stored = parse(format!(r#"{{"username":"{user}","roles":["{user}"],"realm_name":"default_native","realm_type":"native"}}"#).as_bytes()).unwrap().unwrap();
        search_es::xpack::internal::principal_of(&stored).expect("a stored user")
    };
    let (restricted, operator) = (principal("invr"), principal("invo"));
    // A change of the index's fingerprint, made straight on the cluster state.
    let change = |c: std::sync::Arc<Cluster>, value: &'static str| async move {
        c.update(move |st| {
            let mut i = (*st.metadata.indices["inv-chain"]).clone();
            i.settings.set("index.query.default_field", value);
            st.metadata.indices.insert("inv-chain".into(), std::sync::Arc::new(i));
            Ok(())
        })
        .await
    };
    let is_refused = |r: &Result<(), search_es::EsError>| r.as_ref().is_err_and(|e| e.status == 403);
    // The cluster's own work, and a job an operator owns.
    assert!(change(c.clone(), "v1").await.is_ok(), "the cluster's own change");
    assert!(as_owner(&operator, change(c.clone(), "v2")).await.is_ok(), "a job an operator owns");
    let before = fingerprint(&c, "inv-chain");
    // A job a restricted caller owns, changing the state itself.
    let r = as_owner(&restricted, change(c.clone(), "v3")).await;
    assert!(is_refused(&r), "a job its restricted owner's: {:?}", r.err().map(|e| e.status));
    // The same from a task the work was handed to.
    let r = as_owner(&restricted, async { tokio::spawn(carried(change(c.clone(), "v4"))).await.unwrap() }).await;
    assert!(is_refused(&r), "a task that carries the chain: {:?}", r.err().map(|e| e.status));
    // A request by an operator, made inside a restricted owner's job: the operator's
    // principal adds to the chain.
    let (s, v) = as_owner(&restricted, call(&c, "PUT", "/inv-chain/_mapping", r#"{"properties":{"extra":{"type":"keyword"}}}"#, Some("invo"))).await;
    assert!(refused(&(s, v.clone())), "an operator's request inside a restricted owner's job: {s} {}", v.to_json());
    assert_eq!(fingerprint(&c, "inv-chain"), before, "none of the refused changes was made");
    // Outside any job the operator's same request goes through.
    assert_eq!(call(&c, "PUT", "/inv-chain/_mapping", r#"{"properties":{"extra":{"type":"keyword"}}}"#, Some("invo")).await.0, 200);
}

/// Of an alias, a restriction reads the filter, both routings and whether it is hidden: each
/// is a move of the index's fingerprint. (By API an alias request of a caller under a
/// restriction is refused before it changes anything, as on Elasticsearch, so this asks the
/// comparison itself.)
#[tokio::test]
async fn an_aliass_routing_is_part_of_the_fingerprint() {
    use search_es::xpack::security::invariant::Moves;
    let c = cluster().await;
    index(&c, "inv-al").await;
    set_up(&c, &[("POST", "/_aliases", r#"{"actions":[{"add":{"index":"inv-al","alias":"inv-al-a"}}]}"#)]).await;
    for (what, action) in [
        ("its routing", r#"{"add":{"index":"inv-al","alias":"inv-al-a","routing":"1"}}"#),
        ("its search routing", r#"{"add":{"index":"inv-al","alias":"inv-al-a","index_routing":"1","search_routing":"2"}}"#),
        ("whether it is hidden", r#"{"add":{"index":"inv-al","alias":"inv-al-a","is_hidden":true}}"#),
    ] {
        let before = c.state();
        set_up(&c, &[("POST", "/_aliases", &format!(r#"{{"actions":[{action}]}}"#))]).await;
        let moves = Moves::between(&before, &c.state(), &|_| true, &|_| None, &|_, _| false);
        assert!(moves.indices.iter().any(|(names, what)| names.iter().any(|n| n == "inv-al") && what.contains("alias")), "{what}: {:?}", moves.indices);
    }
    // An index made with an alias the state before doesn't have is made another way than
    // its templates make it: only an alias carried from an index that held it goes along.
    let before = c.state();
    set_up(&c, &[("PUT", "/inv-al-new", r#"{"aliases":{"inv-al-fresh":{}}}"#)]).await;
    let without_aliases = |made: &search_es::meta::IndexMeta| {
        let mut alone = made.clone();
        alone.aliases.clear();
        Some(std::sync::Arc::new(alone))
    };
    let moves = Moves::between(&before, &c.state(), &|_| true, &without_aliases, &|_, _| false);
    assert!(moves.indices.iter().any(|(names, what)| names.iter().any(|n| n == "inv-al-new") && what.contains("alias [inv-al-fresh]")), "a new index with an alias of its own: {:?}", moves.indices);

    // A rollover carries the alias as the index it takes over from holds it, its filter and
    // its routing: what reads and writes through the alias reaches the next index the same way.
    set_up(&c, &[
        ("PUT", "/inv-rt-000001", r#"{"aliases":{"inv-rt":{"is_write_index":true,"filter":{"term":{"tenant":"a"}},"index_routing":"7","search_routing":"7,8"}}}"#),
        ("POST", "/inv-rt/_rollover", ""),
    ])
    .await;
    let st = c.state();
    let (old, new) = (&st.metadata.indices["inv-rt-000001"].aliases["inv-rt"], &st.metadata.indices["inv-rt-000002"].aliases["inv-rt"]);
    assert!(new.filter.is_some() && new.filter == old.filter, "the rolled alias's filter");
    assert_eq!((new.index_routing.as_deref(), new.search_routing.as_deref()), (Some("7"), Some("7,8")), "the rolled alias's routing");
}

/// Production runs a bulk and a by-query off the reactor, on a multi-threaded runtime
/// (`rest::dispatch_off_reactor`: `block_in_place`, then a runtime of its own). The chain is a
/// task-local: it is there on that path too.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn the_chain_holds_where_a_bulk_and_a_by_query_run_off_the_reactor() {
    let c = cluster().await;
    index(&c, "inv-mt").await;
    let before = fingerprint(&c, "inv-mt");
    let (s, v) = call(&c, "POST", "/_bulk", &format!("{{\"index\":{{\"_index\":\"inv-mt\",\"_id\":\"w\"}}}}\n{MOVES_A_NAME}\n"), Some("invs")).await;
    assert!(s == 200 && v.to_json().contains("document restriction"), "a bulk item whose new field takes a name: {s} {}", v.to_json());
    let (s, v) = call(&c, "POST", "/inv-mt/_update_by_query?pipeline=inv-moves", "", Some("invr")).await;
    assert!(v.to_json().contains("document restriction"), "an update by query through a pipeline that takes a name: {s} {}", v.to_json());
    let (s, v) = call(&c, "POST", "/inv-mt/_update_by_query?pipeline=inv-moves&wait_for_completion=false", "", Some("invr")).await;
    assert!(s < 300, "the same in the background: {s} {}", v.to_json());
    let task = v.get("task").and_then(Value::as_str).unwrap_or_default().to_string();
    for _ in 0..200 {
        let (_, v) = call(&c, "GET", &format!("/_tasks/{task}"), "", None).await;
        if v.get("completed").and_then(Value::as_bool) == Some(true) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let r = call(&c, "PUT", "/inv-mt/_mapping", r#"{"properties":{"extra":{"type":"keyword"}}}"#, Some("invr")).await;
    assert!(refused(&r), "a mapping update: {} {}", r.0, r.1.to_json());
    assert_eq!(fingerprint(&c, "inv-mt"), before, "nothing moved on the multi-threaded runtime");
}

/// A restriction fails closed on a field it can't read as written. What a restricted writer's
/// first document may do to an unmapped field (the exception) is pick its type, or keep it
/// from being mapped at all; a restriction then matches nothing rather than more. The four
/// shapes review 1 of #2796 ran (each reads the hidden document on Elasticsearch 9.5.5), and
/// the rules by themselves.
#[tokio::test]
async fn a_restriction_matches_nothing_on_a_field_it_cannot_read_as_written() {
    let c = Cluster::in_memory("inv-h2").await;
    // A shape: the index, the restriction, a first document and who sends it (the writer
    // under the restriction, or the operator), then the operator's documents; `sees` are the
    // notes a reader under the restriction reads, and no other.
    struct Shape {
        name: &'static str,
        index: &'static str,
        restriction: &'static str,
        first: &'static str,
        /// The first document is the operator's: the field has the type it gave it.
        by_operator: bool,
        /// Whether the writer's first document is refused: it would map a field the
        /// restriction names.
        refused: bool,
        then: &'static [&'static str],
        sees: &'static [&'static str],
    }
    const LEVELS: &[&str] = &[r#"{"note":"l3","level":3}"#, r#"{"note":"l10","level":10}"#, r#"{"note":"l40","level":40}"#];
    const EMBARGO: &[&str] = &[r#"{"note":"old","publish_at":"2001-01-01T00:00:00Z"}"#, r#"{"note":"embargo","publish_at":"2099-01-01T00:00:00Z"}"#];
    const CLASSIFIED: &[&str] = &[r#"{"note":"open"}"#, r#"{"note":"cls","classified":"top-secret"}"#];
    const JUNK: &str = r#"{"note":"w","j1":1,"j2":1,"j3":1,"j4":1,"j5":1,"j6":1,"j7":1,"j8":1,"j9":1,"j10":1}"#;
    let shapes = [
        // A writer under the restriction doesn't pick the type its field is compared as: the
        // operator's documents do, and the restriction reads what it says.
        Shape { name: "a", index: "{}", restriction: r#"{"range":{"level":{"lte":5}}}"#, first: r#"{"note":"w","level":"1"}"#, by_operator: false, refused: true, then: LEVELS, sees: &["l3"] },
        Shape { name: "b", index: "{}", restriction: r#"{"range":{"publish_at":{"lte":"now"}}}"#, first: r#"{"note":"w","publish_at":"tbd"}"#, by_operator: false, refused: true, then: EMBARGO, sees: &["old"] },
        Shape {
            name: "c",
            index: r#"{"settings":{"index.mapping.ignore_malformed":true}}"#,
            restriction: r#"{"bool":{"must_not":{"exists":{"field":"classified"}}}}"#,
            first: r#"{"note":"w","classified":1}"#,
            by_operator: false,
            refused: true,
            then: CLASSIFIED,
            sees: &["open"],
        },
        // The operator's own first document mapped the field another way than the restriction
        // reads it: the restriction matches nothing, or counts what the type dropped.
        Shape { name: "a2", index: "{}", restriction: r#"{"range":{"level":{"lte":5}}}"#, first: r#"{"note":"w","level":"1"}"#, by_operator: true, refused: false, then: LEVELS, sees: &[] },
        Shape { name: "b2", index: "{}", restriction: r#"{"range":{"publish_at":{"lte":"now"}}}"#, first: r#"{"note":"w","publish_at":"tbd"}"#, by_operator: true, refused: false, then: EMBARGO, sees: &[] },
        Shape {
            name: "c2",
            index: r#"{"settings":{"index.mapping.ignore_malformed":true}}"#,
            restriction: r#"{"bool":{"must_not":{"exists":{"field":"classified"}}}}"#,
            first: r#"{"note":"w","classified":1}"#,
            by_operator: true,
            refused: false,
            then: CLASSIFIED,
            sees: &["open"],
        },
        // A writer fills the field limit with fields no restriction names, so the field the
        // restriction names is never mapped, or the leaf under its object never is.
        Shape {
            name: "d",
            index: r#"{"settings":{"index.mapping.total_fields.limit":8,"index.mapping.total_fields.ignore_dynamic_beyond_limit":true}}"#,
            restriction: r#"{"bool":{"must_not":{"term":{"flag":"yes"}}}}"#,
            first: JUNK,
            by_operator: false,
            refused: false,
            then: &[r#"{"note":"plain"}"#, r#"{"note":"flagged","flag":"yes"}"#],
            sees: &[],
        },
        Shape {
            name: "e",
            index: r#"{"settings":{"index.mapping.total_fields.limit":8,"index.mapping.total_fields.ignore_dynamic_beyond_limit":true},"mappings":{"properties":{"classified":{"properties":{"a":{"type":"keyword"}}}}}}"#,
            restriction: r#"{"bool":{"must_not":{"exists":{"field":"classified"}}}}"#,
            first: JUNK,
            by_operator: false,
            refused: false,
            then: &[r#"{"note":"open"}"#, r#"{"note":"cls","classified":{"level":"top"}}"#],
            sees: &["open", "w"],
        },
    ];
    for sh in &shapes {
        let (i, w, r) = (format!("h2-{}", sh.name), format!("h2w{}", sh.name), format!("h2r{}", sh.name));
        set_up(&c, &[
            ("PUT", &format!("/{i}"), sh.index),
            ("PUT", &format!("/_security/role/{w}"), &format!(r#"{{"indices":[{{"names":["{i}"],"privileges":["write","auto_configure"]}},{{"names":["{i}"],"privileges":["read"],"query":{}}}]}}"#, sh.restriction)),
            ("PUT", &format!("/_security/user/{w}"), &format!(r#"{{"password":"{w}-password-1","roles":["{w}"]}}"#)),
            ("PUT", &format!("/_security/role/{r}"), &format!(r#"{{"indices":[{{"names":["{i}"],"privileges":["read"],"query":{}}}]}}"#, sh.restriction)),
            ("PUT", &format!("/_security/user/{r}"), &format!(r#"{{"password":"{r}-password-1","roles":["{r}"]}}"#)),
        ])
        .await;
        let before = fingerprint(&c, &i);
        let first = call(&c, "PUT", &format!("/{i}/_doc/w"), sh.first, if sh.by_operator { None } else { Some(&w) }).await;
        match sh.refused {
            true => assert!(refused(&first) && fingerprint(&c, &i) == before, "shape {}: the writer's first document maps the restriction's field: {} {}", sh.name, first.0, first.1.to_json()),
            false => assert_eq!(first.0, 201, "shape {}: the first document: {}", sh.name, first.1.to_json()),
        }
        for (n, doc) in sh.then.iter().enumerate() {
            let (s, v) = call(&c, "PUT", &format!("/{i}/_doc/o{n}"), doc, None).await;
            assert_eq!(s, 201, "shape {}: the operator's document {n}: {}", sh.name, v.to_json());
        }
        assert!(call(&c, "POST", &format!("/{i}/_refresh"), "", None).await.0 < 300);
        for user in [&w, &r] {
            let (s, v) = call(&c, "POST", &format!("/{i}/_search"), MATCH_ALL, Some(user)).await;
            let t = v.to_json();
            let mut saw: Vec<&str> = ["w", "l3", "l10", "l40", "old", "embargo", "open", "cls", "plain", "flagged"].into_iter().filter(|n| t.contains(&format!(r#""note":"{n}""#))).collect();
            saw.sort_unstable();
            assert!(s == 200 && saw == sh.sees, "shape {}: {user} reads {saw:?}, expected {:?}: {s} {t}", sh.name, sh.sees);
            let (s, v) = call(&c, "POST", &format!("/{i}/_count"), MATCH_ALL, Some(user)).await;
            assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(sh.sees.len() as i64), "shape {}: {user}'s count: {s} {}", sh.name, v.to_json());
        }
        // The hidden documents by id: the last of the operator's in each shape.
        let (s, v) = call(&c, "GET", &format!("/{i}/_doc/o{}", sh.then.len() - 1), "", Some(&r)).await;
        assert_eq!(s, 404, "shape {}: the hidden document by id: {}", sh.name, v.to_json());
    }

    // The rules by themselves, on one index with `tenant` a keyword, `n` a long, `when` a
    // date, an object with a leaf and one without, and a vector for a k-NN search.
    set_up(&c, &[
        (
            "PUT",
            "/h2-rules",
            r#"{"mappings":{"dynamic":false,"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"},"n":{"type":"long"},"when":{"type":"date"},"obj":{"properties":{"leaf":{"type":"keyword"}}},"bare":{"type":"object"},"vec":{"type":"dense_vector","dims":2}}}}"#,
        ),
        ("PUT", "/h2-rules/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","n":1,"when":1500,"obj":{"leaf":"x"},"vec":[1.0,0.0],"_flag":"no"}"#),
        ("PUT", "/h2-rules/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","n":9,"when":50000,"vec":[0.9,0.1],"_flag":"yes"}"#),
    ])
    .await;
    // (the restriction, what its reader sees)
    let rules = [
        ("a term on a mapped field", r#"{"term":{"tenant":"a"}}"#, "a-only"),
        ("a negated term on a mapped field", r#"{"bool":{"must_not":{"term":{"tenant":"b"}}}}"#, "a-only"),
        ("a numeric range on a numeric field", r#"{"range":{"n":{"lte":5}}}"#, "a-only"),
        ("a text range on a string field", r#"{"range":{"tenant":{"lte":"a"}}}"#, "a-only"),
        ("a term on an unmapped field", r#"{"term":{"nope":"x"}}"#, ""),
        ("a negated term on an unmapped field", r#"{"bool":{"must_not":{"term":{"nope":"x"}}}}"#, ""),
        ("a negated exists on an unmapped field", r#"{"bool":{"must_not":{"exists":{"field":"nope"}}}}"#, ""),
        ("a negated range on an unmapped field", r#"{"bool":{"must_not":{"range":{"nope":{"gt":5}}}}}"#, ""),
        ("an unmapped field beside a mapped one", r#"{"bool":{"filter":[{"term":{"tenant":"a"}}],"must_not":[{"term":{"nope":"x"}}]}}"#, ""),
        ("a negated query_string on a pattern that reaches no field", r#"{"bool":{"must_not":{"query_string":{"query":"x","fields":["nop*"]}}}}"#, ""),
        ("a numeric range on a string field", r#"{"range":{"tenant":{"lte":5}}}"#, ""),
        ("a negated numeric range on a string field", r#"{"bool":{"must_not":{"range":{"tenant":{"gt":5}}}}}"#, ""),
        ("a date-math range on a string field", r#"{"range":{"tenant":{"lte":"now"}}}"#, ""),
        ("a term on a metadata field", r#"{"term":{"_id":"a"}}"#, "a-only"),
        // A number on a date field is milliseconds, as on Elasticsearch: 50000 is past 2000.
        ("a numeric range on a date field", r#"{"range":{"when":{"lte":2000}}}"#, "a-only"),
        // What passes for unmapped is a metadata field by its exact name, and an object with
        // a leaf under `exists`: nothing else.
        ("a negated term on a field named like a metadata field", r#"{"bool":{"must_not":{"term":{"_flag":"yes"}}}}"#, ""),
        ("a negated term on a name with a star", r#"{"bool":{"must_not":{"term":{"no*pe":"x"}}}}"#, ""),
        ("a negated term on an object's path", r#"{"bool":{"must_not":{"term":{"obj":"x"}}}}"#, ""),
        ("an exists on an object with a leaf", r#"{"exists":{"field":"obj"}}"#, "a-only"),
        ("a negated exists on an object with a leaf", r#"{"bool":{"must_not":{"exists":{"field":"obj"}}}}"#, "b-only"),
        ("a negated exists on an object with no leaf", r#"{"bool":{"must_not":{"exists":{"field":"bare"}}}}"#, ""),
        ("a negated nested on a path the index doesn't map, forgiven", r#"{"bool":{"must_not":{"nested":{"path":"nope","ignore_unmapped":true,"query":{"match_all":{}}}}}}"#, ""),
        ("a negated parent_id on an index with no join field, forgiven", r#"{"bool":{"must_not":{"parent_id":{"type":"child","id":"1","ignore_unmapped":true}}}}"#, ""),
    ];
    for (n, (what, restriction, sees)) in rules.iter().enumerate() {
        let u = format!("h2u{n}");
        set_up(&c, &[
            ("PUT", &format!("/_security/role/{u}"), &format!(r#"{{"indices":[{{"names":["h2-rules"],"privileges":["read"],"query":{restriction}}}]}}"#)),
            ("PUT", &format!("/_security/user/{u}"), &format!(r#"{{"password":"{u}-password-1","roles":["{u}"]}}"#)),
        ])
        .await;
        // A search, and a k-NN search by the query and by the search's own section: its
        // pre-filter is the same restriction, built by the same rules.
        for (how, body) in [
            ("a search", MATCH_ALL),
            ("a knn query", r#"{"query":{"knn":{"field":"vec","query_vector":[1.0,0.0],"k":5,"num_candidates":10}}}"#),
            ("a knn search", r#"{"knn":{"field":"vec","query_vector":[1.0,0.0],"k":5,"num_candidates":10}}"#),
        ] {
            let (s, v) = call(&c, "POST", "/h2-rules/_search", body, Some(&u)).await;
            let t = v.to_json();
            let saw: Vec<&str> = ["a-only", "b-only"].into_iter().filter(|n| t.contains(n)).collect();
            assert!(s == 200 && saw.join(",") == *sees, "{what}, {how}: sees [{}], expected [{sees}]: {s} {t}", saw.join(","));
        }
        for id in ["a", "b"] {
            let got = call(&c, "GET", &format!("/h2-rules/_doc/{id}"), "", Some(&u)).await.0;
            assert_eq!(got == 200, sees.contains(&format!("{id}-only")), "{what}: get of [{id}] answered {got}");
        }
    }
}

/// The root rule of the exception (`xpack::security::named`): a field a restriction reaching
/// the index names doesn't get its type from a writer under a restriction. Each row is an
/// index the operator made, the restriction of its writer and its reader, and the writer's
/// first document.
#[tokio::test]
async fn a_field_a_restriction_names_gets_no_type_from_a_restricted_writer() {
    let c = Cluster::in_memory("inv-wt").await;
    set_up(&c, &[
        ("PUT", "/_security/role/wto", r#"{"indices":[{"names":["wt-*"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/user/wto", r#"{"password":"wto-password-1","roles":["wto"]}"#),
    ])
    .await;
    const BARE: &str = "{}";
    const RUNTIME: &str = r#"{"mappings":{"dynamic":"runtime"}}"#;
    // (what, the index, the restriction, the writer's document, refused)
    let rows: &[(&str, &str, &str, &str, bool)] = &[
        ("a range's field, a number", BARE, r#"{"range":{"level":{"lte":5}}}"#, r#"{"level":"1"}"#, true),
        ("a range's field, a string bound", BARE, r#"{"range":{"level":{"lte":"5"}}}"#, r#"{"level":"1"}"#, true),
        ("a date range's field", BARE, r#"{"range":{"publish_at":{"lte":"2025-01-01"}}}"#, r#"{"publish_at":"tbd"}"#, true),
        ("any field under a query_string, which names every field", BARE, r#"{"query_string":{"query":"level:<=5"}}"#, r#"{"other":"x"}"#, true),
        ("any field under a kql query", BARE, r#"{"bool":{"must_not":{"kql":{"query":"level <= 5"}}}}"#, r#"{"other":"x"}"#, true),
        ("any field under a script", BARE, r#"{"script":{"script":"doc.containsKey('flag')"}}"#, r#"{"other":"x"}"#, true),
        ("a runtime field under the name, where the mapping is dynamic: runtime", RUNTIME, r#"{"range":{"level":{"lte":5}}}"#, r#"{"level":"1"}"#, true),
        ("a runtime field under an exists' name", RUNTIME, r#"{"bool":{"must_not":{"exists":{"field":"classified"}}}}"#, r#"{"classified":1}"#, true),
        (
            "a pass-through leaf that takes the bare name",
            r#"{"mappings":{"properties":{"attrs":{"type":"passthrough","priority":10},"res":{"type":"passthrough","priority":20}}}}"#,
            r#"{"bool":{"must_not":{"term":{"level":"secret"}}}}"#,
            r#"{"res":{"level":"x"}}"#,
            true,
        ),
        (
            "a copy_to target the restriction names",
            r#"{"mappings":{"dynamic_templates":[{"s":{"match":"src*","mapping":{"type":"keyword","copy_to":"level_all"}}}]}}"#,
            r#"{"range":{"level_all":{"lte":5}}}"#,
            r#"{"src1":"1"}"#,
            true,
        ),
        ("a leaf under an object the restriction names", BARE, r#"{"bool":{"must_not":{"exists":{"field":"classified"}}}}"#, r#"{"classified":{"a":1}}"#, true),
        (
            "another leaf under an object the restriction names, which has one",
            r#"{"mappings":{"properties":{"classified":{"properties":{"a":{"type":"keyword"}}}}}}"#,
            r#"{"bool":{"must_not":{"exists":{"field":"classified"}}}}"#,
            r#"{"classified":{"b":1}}"#,
            true,
        ),
        ("an object where the restriction names a field", BARE, r#"{"term":{"owner":"a"}}"#, r#"{"owner":{"x":1}}"#, true),
        ("a field a lenient match names, on an index that ignores malformed values", r#"{"settings":{"index.mapping.ignore_malformed":true}}"#, r#"{"bool":{"must_not":{"match":{"status":{"query":"secret","lenient":true}}}}}"#, r#"{"status":1}"#, true),
        // A keyword by the operator's own dynamic template is still the writer's to pick (a
        // string or a number).
        (
            "a range's field the mapping's dynamic template makes a keyword",
            r#"{"mappings":{"dynamic_templates":[{"s":{"match_mapping_type":"string","mapping":{"type":"keyword"}}}]}}"#,
            r#"{"range":{"level":{"lte":"5"}}}"#,
            r#"{"level":"1"}"#,
            true,
        ),
        // The sub-field a string is usually compared by: nothing maps a sub-field alone, and
        // its parent would be the document's `text`.
        ("a term's sub-field", BARE, r#"{"term":{"owner.keyword":"a"}}"#, r#"{"owner":"a"}"#, true),
        ("a term's field whose literal is a number", BARE, r#"{"term":{"owner":5}}"#, r#"{"owner":"x"}"#, true),
        ("a terms' field with a number among its literals", BARE, r#"{"terms":{"owner":["a",5]}}"#, r#"{"owner":"a"}"#, true),
        ("a term's field another clause names too", BARE, r#"{"bool":{"filter":[{"term":{"owner":"a"}},{"prefix":{"owner":"a"}}]}}"#, r#"{"owner":"a"}"#, true),
        ("a term's field under a template with a section", BARE, r#"{"template":{"source":"{\"bool\":{\"filter\":[{{#_user.metadata.x}}{\"term\":{\"level\":\"a\"}}{{/_user.metadata.x}}]}}"}}"#, r#"{"other":"x"}"#, true),
        // A runtime field's script reads fields its name doesn't spell.
        (
            "a field a named runtime field's script reads",
            r#"{"settings":{"index.mapping.ignore_malformed":true},"mappings":{"runtime":{"is_secret":{"type":"boolean","script":{"source":"emit(doc.containsKey('visibility.keyword') && doc['visibility.keyword'].size() > 0 && doc['visibility.keyword'].value == 'secret')"}}}}}"#,
            r#"{"bool":{"must_not":{"term":{"is_secret":true}}}}"#,
            r#"{"visibility":1}"#,
            true,
        ),
        // A template's variable that is more than a value: a clause of the user's, a part of
        // a field's name.
        ("any field under a template whose variable is a clause", BARE, r#"{"template":{"source":"{\"bool\":{\"filter\":[{{{_user.metadata.f}}}]}}"}}"#, r#"{"other":"x"}"#, true),
        ("any field under a template whose variable is part of a name", BARE, r#"{"template":{"source":"{\"range\":{\"{{_user.metadata.p}}x\":{\"lte\":\"x\"}}}"}}"#, r#"{"other":"x"}"#, true),
        // Strings the index maps differently say no one type, and a mapping that copies its
        // values elsewhere is more than the field.
        ("a terms' field whose strings the index maps differently", BARE, r#"{"terms":{"day":["x","2026-01-01"]}}"#, r#"{"day":"x"}"#, true),
        (
            "a string term's field the index's dynamic template copies elsewhere",
            r#"{"mappings":{"dynamic_templates":[{"s":{"match_mapping_type":"string","mapping":{"type":"keyword","copy_to":"all"}}}]}}"#,
            r#"{"term":{"owner":"a"}}"#,
            r#"{"owner":"a"}"#,
            true,
        ),
        // A pass-through object's leaf could answer the name later: a field at the root
        // would answer it first, for good.
        (
            "a string term's field where a pass-through leaf could answer the name",
            r#"{"mappings":{"properties":{"attributes":{"type":"passthrough","priority":10}}}}"#,
            r#"{"bool":{"must_not":{"term":{"owner":"secretteam"}}}}"#,
            r#"{"owner":"x"}"#,
            true,
        ),
        // What a writer under a restriction still maps: a field no restriction names, and a
        // field restrictions name only as a string of a term, as the index maps that string
        // (`text` here), whatever the writer's own value is.
        ("a field no restriction names", BARE, r#"{"term":{"owner":"a"}}"#, r#"{"other":"x"}"#, false),
        ("a string term's field", BARE, r#"{"term":{"owner":"a"}}"#, r#"{"owner":"a","other":"x"}"#, false),
        ("a string terms' field, by a number", BARE, r#"{"terms":{"owner":["a","b"]}}"#, r#"{"owner":7}"#, false),
        ("a templated string term's field", BARE, r#"{"template":{"source":{"term":{"owner":"{{_user.username}}"}}}}"#, r#"{"owner":"x"}"#, false),
        ("a string term's field on an index with an ignore_above of its own", r#"{"settings":{"index.mapping.ignore_above":3}}"#, r#"{"term":{"owner":"a"}}"#, r#"{"owner":"a"}"#, false),
    ];
    for (n, (what, index, restriction, doc, refuse)) in rows.iter().enumerate() {
        let (i, w) = (format!("wt-{n}"), format!("wtw{n}"));
        set_up(&c, &[
            ("PUT", &format!("/{i}"), index),
            ("PUT", &format!("/_security/role/{w}"), &format!(r#"{{"indices":[{{"names":["{i}"],"privileges":["write","auto_configure"]}},{{"names":["{i}"],"privileges":["read"],"query":{restriction}}}]}}"#)),
            ("PUT", &format!("/_security/user/{w}"), &format!(r#"{{"password":"{w}-password-1","roles":["{w}"]}}"#)),
        ])
        .await;
        let before = fingerprint(&c, &i);
        let r = call(&c, "PUT", &format!("/{i}/_doc/w"), doc, Some(&w)).await;
        match refuse {
            true => {
                // A `copy_to` target is mapped in a round of its own: the field that copies is
                // mapped by then (no restriction names it), the target never is.
                let unchanged = fingerprint(&c, &i) == before || (what.contains("copy_to") && !call(&c, "GET", &format!("/{i}/_mapping"), "", None).await.1.to_json().contains(r#""level_all":{"#));
                assert!(refused(&r) && unchanged, "{what}, by the writer under the restriction: {} {}", r.0, r.1.to_json());
                let before = fingerprint(&c, &i);
                // The same document by a writer that reads every document maps it, as its value says.
                let (s, v) = call(&c, "PUT", &format!("/{i}/_doc/w"), doc, Some("wto")).await;
                assert!(s == 201 && fingerprint(&c, &i) != before, "{what}, by the operator: {s} {}", v.to_json());
            }
            false => {
                assert_eq!(r.0, 201, "{what}, by the writer under the restriction: {}", r.1.to_json());
                let mapped = call(&c, "GET", &format!("/{i}/_mapping"), "", None).await.1;
                let field = |f: &str| mapped.get(&i).and_then(|m| m.get("mappings")).and_then(|m| m.get("properties")).and_then(|p| p.get(f)).map(Value::to_json).unwrap_or_default();
                if doc.contains("owner") {
                    assert!(field("owner").starts_with(r#"{"type":"text""#), "{what}: the field is mapped as the index maps the restriction's string: {}", field("owner"));
                }
                if doc.contains("other") {
                    assert!(field("other").contains(r#""type":"text""#), "{what}: a field no restriction names is mapped by its value: {}", field("other"));
                }
            }
        }
    }
    // The operator's own first document maps a string term's field as its value says, as on
    // Elasticsearch: the type is theirs to give.
    let term_row = rows.iter().position(|r| r.0 == "a string term's field").unwrap() + 100;
    set_up(&c, &[("PUT", &format!("/wt-{term_row}/_doc/w"), r#"{"owner":"a"}"#)]).await;
    let mapped = call(&c, "GET", &format!("/wt-{term_row}/_mapping"), "", None).await.1.to_json();
    assert!(mapped.contains(r#""owner":{"type":"text""#), "the operator's own first document: {mapped}");

    // A restriction is counted wherever it is kept: another reader's role, an API key's own
    // descriptor, the filter of an alias, each naming a field the writer's own doesn't.
    set_up(&c, &[
        ("PUT", "/wt-far", r#"{"aliases":{"wt-far-view":{"filter":{"range":{"alias_level":{"lte":5}}}}}}"#),
        ("PUT", "/_security/role/wtfw", r#"{"indices":[{"names":["wt-far"],"privileges":["write","auto_configure"]},{"names":["wt-far"],"privileges":["read"],"query":{"term":{"owner":"a"}}}]}"#),
        ("PUT", "/_security/user/wtfw", r#"{"password":"wtfw-password-1","roles":["wtfw"]}"#),
        ("PUT", "/_security/role/wtfr", r#"{"indices":[{"names":["wt-f*"],"privileges":["read"],"query":{"range":{"role_level":{"lte":5}}}}]}"#),
        ("POST", "/_security/api_key", r#"{"name":"wt-far-key","role_descriptors":{"k":{"indices":[{"names":["wt-far"],"privileges":["read"],"query":{"range":{"key_level":{"lte":5}}}}]}}}"#),
    ])
    .await;
    let before = fingerprint(&c, "wt-far");
    for field in ["role_level", "key_level", "alias_level"] {
        let r = call(&c, "POST", "/wt-far/_doc", &format!(r#"{{"{field}":"1"}}"#), Some("wtfw")).await;
        assert!(refused(&r) && r.1.to_json().contains(field) && fingerprint(&c, "wt-far") == before, "[{field}], which a restriction kept elsewhere names: {} {}", r.0, r.1.to_json());
    }
    let (s, v) = call(&c, "POST", "/wt-far/_doc", r#"{"unnamed_level":"1"}"#, Some("wtfw")).await;
    assert_eq!(s, 201, "a field none of them names: {}", v.to_json());

    // The shared index of Elasticsearch's own pattern: each reader's first documents map the
    // field the readers' role queries name, as an operator's would, and each reads its own.
    set_up(&c, &[
        ("PUT", "/_ingest/pipeline/wt-user", r#"{"processors":[{"set_security_user":{"field":"user","properties":["username","roles"]}}]}"#),
        ("PUT", "/_security/role/wt_x", r#"{"cluster":["all"],"indices":[{"names":["wt-shared"],"privileges":["all"],"query":{"term":{"user.roles":"wt_x"}}}]}"#),
        ("PUT", "/_security/role/wt_y", r#"{"cluster":["all"],"indices":[{"names":["wt-shared"],"privileges":["all"],"query":{"term":{"user.roles":"wt_y"}}}]}"#),
        ("PUT", "/_security/user/wtx", r#"{"password":"wtx-password-1","roles":["wt_x"]}"#),
        ("PUT", "/_security/user/wty", r#"{"password":"wty-password-1","roles":["wt_y"]}"#),
    ])
    .await;
    for (user, note) in [("wtx", "x-only"), ("wty", "y-only")] {
        let (s, v) = call(&c, "PUT", &format!("/wt-shared/_doc/{user}?pipeline=wt-user&refresh=true"), &format!(r#"{{"note":"{note}"}}"#), Some(user)).await;
        assert_eq!(s, 201, "{user}'s first document: {}", v.to_json());
    }
    let mapped = call(&c, "GET", "/wt-shared/_mapping", "", None).await.1.to_json();
    assert!(mapped.contains(r#""roles":{"type":"text","fields":{"keyword":{"type":"keyword","ignore_above":256}}}"#), "the role queries' field, as on Elasticsearch: {mapped}");
    set_up(&c, &[("PUT", "/wt-shared/_doc/o?refresh=true", r#"{"note":"o-only","user":{"roles":["wt_z"]}}"#)]).await;
    for (user, sees) in [("wtx", "x-only"), ("wty", "y-only")] {
        let (s, v) = call(&c, "POST", "/wt-shared/_search", MATCH_ALL, Some(user)).await;
        let t = v.to_json();
        let saw: Vec<&str> = ["x-only", "y-only", "o-only"].into_iter().filter(|n| t.contains(n)).collect();
        assert!(s == 200 && saw == [sees], "{user} reads {saw:?}: {s} {t}");
    }

    // An API key's descriptors count where the key reads: not a key whose owner's roles
    // don't read the index, whatever its own descriptor says (anyone who may make a key
    // would otherwise stop every restricted writer of the cluster), and not one that is
    // invalidated.
    set_up(&c, &[
        ("PUT", "/_security/role/wtatk", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["atk-*"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/user/wtatk", r#"{"password":"wtatk-password-1","roles":["wtatk"]}"#),
        ("PUT", "/wt-dz", "{}"),
        ("PUT", "/_security/role/wtdz", r#"{"indices":[{"names":["wt-dz"],"privileges":["write","auto_configure"]},{"names":["wt-dz"],"privileges":["read"],"query":{"term":{"owner":"a"}}}]}"#),
        ("PUT", "/_security/user/wtdz", r#"{"password":"wtdz-password-1","roles":["wtdz"]}"#),
    ])
    .await;
    let (s, v) = call(&c, "POST", "/_security/api_key", r#"{"name":"atk","role_descriptors":{"k":{"indices":[{"names":["*"],"privileges":["read"],"query":{"query_string":{"query":"a:b"}}}]}}}"#, Some("wtatk")).await;
    assert_eq!(s, 200, "a key of a user that reads nothing here: {}", v.to_json());
    let (s, v) = call(&c, "POST", "/wt-dz/_doc", r#"{"f1":"x"}"#, Some("wtdz")).await;
    assert_eq!(s, 201, "a restricted writer's new field, beside a key that reads nothing of the index: {}", v.to_json());
    // A key whose owner reads the index counts (the superuser's, above, on wt-far), until it
    // is invalidated.
    let (s, v) = call(&c, "POST", "/_security/api_key", r#"{"name":"wt-dz-key","role_descriptors":{"k":{"indices":[{"names":["wt-dz"],"privileges":["read"],"query":{"range":{"key_level":{"lte":5}}}}]}}}"#, None).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let id = v.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    let r = call(&c, "POST", "/wt-dz/_doc", r#"{"key_level":"1"}"#, Some("wtdz")).await;
    assert!(refused(&r), "a field a live key's descriptor names: {} {}", r.0, r.1.to_json());
    set_up(&c, &[("DELETE", "/_security/api_key", &format!(r#"{{"ids":["{id}"]}}"#))]).await;
    let (s, v) = call(&c, "POST", "/wt-dz/_doc", r#"{"key_level":"1"}"#, Some("wtdz")).await;
    assert_eq!(s, 201, "the same field once the key is invalidated: {}", v.to_json());
    // And a key that has expired.
    set_up(&c, &[("POST", "/_security/api_key", r#"{"name":"wt-dz-gone","expiration":"1ms","role_descriptors":{"k":{"indices":[{"names":["wt-dz"],"privileges":["read"],"query":{"range":{"gone_level":{"lte":5}}}}]}}}"#)]).await;
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let (s, v) = call(&c, "POST", "/wt-dz/_doc", r#"{"gone_level":"1"}"#, Some("wtdz")).await;
    assert_eq!(s, 201, "a field only an expired key's descriptor names: {}", v.to_json());
    // And a key an API key made, once the key that made it is invalidated: it reads nothing.
    let (s, v) = call(&c, "POST", "/_security/api_key", r#"{"name":"wt-dz-maker"}"#, None).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (maker, encoded) = (v.get("id").and_then(Value::as_str).unwrap_or_default().to_string(), v.get("encoded").and_then(Value::as_str).unwrap_or_default().to_string());
    let mut req = EsRequest::json("POST", "/_security/api_key", r#"{"name":"wt-dz-made","role_descriptors":{"k":{"indices":[{"names":["wt-dz"],"privileges":["read"],"query":{"range":{"made_level":{"lte":5}}}}]}}}"#.to_string());
    req.headers.push(("Authorization".into(), format!("ApiKey {encoded}")));
    let r = search_es::handle(&c, req).await;
    assert_eq!(r.status, 200, "a key's key: {}", String::from_utf8_lossy(&r.body));
    let r = call(&c, "POST", "/wt-dz/_doc", r#"{"made_level":"1"}"#, Some("wtdz")).await;
    assert!(refused(&r), "a field a live key's key's descriptor names: {} {}", r.0, r.1.to_json());
    set_up(&c, &[("DELETE", "/_security/api_key", &format!(r#"{{"ids":["{maker}"]}}"#))]).await;
    let (s, v) = call(&c, "POST", "/wt-dz/_doc", r#"{"made_level":"1"}"#, Some("wtdz")).await;
    assert_eq!(s, 201, "the same field once the key that made its key is invalidated: {}", v.to_json());
}

/// The one field of a restriction a writer under it may map: a name restrictions use only as
/// a string of a `term`, mapped as the index's own dynamic rules map that string. Each row
/// is a pair of indices with the same documents of the operator's: in one the operator
/// writes first, in the other a writer under the restriction does. The field is mapped the
/// same in both and the reader reads the same documents (review 3 of #2796, H1).
#[tokio::test]
async fn a_named_field_is_mapped_as_the_index_maps_the_restrictions_literal() {
    let c = Cluster::in_memory("inv-lit").await;
    const LOWERCASE: &str = r#"{"settings":{"analysis":{"normalizer":{"lc":{"type":"custom","filter":["lowercase"]}}}},"mappings":{"dynamic_templates":[{"s":{"match_mapping_type":"string","mapping":{"type":"keyword","normalizer":"lc"}}}]}}"#;
    // (name, the index, the field, the restriction, the operator's values with their notes,
    //  the notes the reader may read, the field's type)
    #[allow(clippy::type_complexity)]
    let rows: &[(&str, &str, &str, &str, &[(&str, &str)], &[&str], &str)] = &[
        (
            "default",
            "{}",
            "cls",
            r#"{"bool":{"must_not":{"term":{"cls":"secret"}}}}"#,
            &[("open", r#""public""#), ("sec", r#""secret""#), ("topsec", r#""top secret""#), ("capsec", r#""Secret""#)],
            &["open"],
            "text",
        ),
        (
            "template",
            LOWERCASE,
            "cls",
            r#"{"bool":{"must_not":{"term":{"cls":"secret"}}}}"#,
            &[("open", r#""public""#), ("sec", r#""secret""#), ("topsec", r#""top secret""#), ("capsec", r#""Secret""#)],
            &["open", "topsec"],
            "keyword",
        ),
        (
            "date",
            "{}",
            "day",
            r#"{"bool":{"must_not":{"term":{"day":"2026-01-01"}}}}"#,
            &[("open", r#""2026-02-01""#), ("day0", r#""2026-01-01""#), ("dayt", r#""2026-01-01T00:00:00.000Z""#)],
            &["open"],
            "date",
        ),
        (
            "numeric",
            r#"{"mappings":{"numeric_detection":true}}"#,
            "lvl",
            r#"{"bool":{"must_not":{"term":{"lvl":"5"}}}}"#,
            &[("open", "7"), ("n5", "5"), ("n50", "5.0")],
            &["open"],
            "long",
        ),
    ];
    for (name, index, field, restriction, docs, sees, ty) in rows {
        let (op, wr, w, r) = (format!("lit-{name}-op"), format!("lit-{name}-wr"), format!("litw{name}"), format!("litr{name}"));
        set_up(&c, &[
            ("PUT", &format!("/{op}"), index),
            ("PUT", &format!("/{wr}"), index),
            ("PUT", &format!("/_security/role/{w}"), &format!(r#"{{"indices":[{{"names":["lit-{name}-*"],"privileges":["write","auto_configure"]}},{{"names":["lit-{name}-*"],"privileges":["read"],"query":{restriction}}}]}}"#)),
            ("PUT", &format!("/_security/user/{w}"), &format!(r#"{{"password":"{w}-password-1","roles":["{w}"]}}"#)),
            ("PUT", &format!("/_security/role/{r}"), &format!(r#"{{"indices":[{{"names":["lit-{name}-*"],"privileges":["read"],"query":{restriction}}}]}}"#)),
            ("PUT", &format!("/_security/user/{r}"), &format!(r#"{{"password":"{r}-password-1","roles":["{r}"]}}"#)),
        ])
        .await;
        // The writer's own value is a word the field's type may refuse: it decides nothing,
        // and whether its document is kept is its own matter.
        let writes = |i: String| {
            let (c, w, field) = (&c, w.clone(), *field);
            async move { call(c, "PUT", &format!("/{i}/_doc/w"), &format!(r#"{{"note":"w","{field}":"x"}}"#), Some(&w)).await }
        };
        let operators = |i: String| {
            let c = &c;
            async move {
                for (note, value) in docs.iter() {
                    let (s, v) = call(c, "PUT", &format!("/{i}/_doc/{note}"), &format!(r#"{{"note":"{note}","{field}":{value}}}"#), None).await;
                    assert_eq!(s, 201, "{name}: the operator's [{note}] into {i}: {}", v.to_json());
                }
            }
        };
        let first = writes(wr.clone()).await;
        assert!(!refused(&first), "{name}: the writer's first document: {} {}", first.0, first.1.to_json());
        operators(wr.clone()).await;
        operators(op.clone()).await;
        writes(op.clone()).await;
        let mapping = |i: String| {
            let c = &c;
            async move { call(c, "GET", &format!("/{i}/_mapping/field/{field}"), "", None).await.1.get(&i).map(Value::to_json).unwrap_or_default() }
        };
        let (m_op, m_wr) = (mapping(op.clone()).await, mapping(wr.clone()).await);
        assert!(m_op == m_wr && m_wr.contains(&format!(r#""type":"{ty}""#)), "{name}: the field where the operator wrote first: {m_op}; where the writer did: {m_wr}");
        for i in [&op, &wr] {
            assert!(call(&c, "POST", &format!("/{i}/_refresh"), "", None).await.0 < 300);
            let (s, v) = call(&c, "POST", &format!("/{i}/_search"), MATCH_ALL, Some(&r)).await;
            let t = v.to_json();
            let mut saw: Vec<&str> = docs.iter().map(|(n, _)| *n).filter(|n| t.contains(&format!(r#""note":"{n}""#))).collect();
            saw.sort_unstable();
            let mut want = sees.to_vec();
            want.sort_unstable();
            assert!(s == 200 && saw == want, "{name}, {i}: the reader reads {saw:?}, expected {want:?}: {s} {t}");
        }
    }
    // The writer's value decides nothing: a word and a number make the same field.
    set_up(&c, &[
        ("PUT", "/_security/role/litv", r#"{"indices":[{"names":["lit-v-*"],"privileges":["write","auto_configure","create_index"]},{"names":["lit-v-*"],"privileges":["read"],"query":{"term":{"lvl":"5"}}}]}"#),
        ("PUT", "/_security/user/litv", r#"{"password":"litv-password-1","roles":["litv"]}"#),
    ])
    .await;
    let mut made = Vec::new();
    for (i, value) in [("lit-v-word", r#""x""#), ("lit-v-number", "7")] {
        let (s, v) = call(&c, "PUT", &format!("/{i}/_doc/w"), &format!(r#"{{"lvl":{value}}}"#), Some("litv")).await;
        assert_eq!(s, 201, "{i}: {}", v.to_json());
        made.push(call(&c, "GET", &format!("/{i}/_mapping"), "", None).await.1.get(i).map(Value::to_json).unwrap_or_default());
    }
    assert!(made[0] == made[1] && made[0].contains(r#""lvl":{"type":"text""#), "a word: {}; a number: {}", made[0], made[1]);
}

/// What a writer under a restriction typed by its own value is on record with the index
/// (`IndexMeta::typed_by_restricted`). No restriction named the field then, or the document
/// would have been refused; one that names it later reads nothing of the index until a
/// caller that reads every document states the field's type (review 3 of #2796, M5).
#[tokio::test]
async fn a_field_a_restricted_writer_typed_reads_nothing_until_its_type_is_stated() {
    let c = Cluster::in_memory("inv-tb").await;
    let typed = |i: &str| c.state().metadata.indices[i].typed_by_restricted.iter().cloned().collect::<Vec<_>>().join(",");
    set_up(&c, &[
        ("PUT", "/tb-a", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"}}}}"#),
        ("PUT", "/tb-rt", r#"{"mappings":{"dynamic":"runtime","properties":{"tenant":{"type":"keyword"}}}}"#),
        ("PUT", "/_security/role/tbw", r#"{"indices":[{"names":["tb-*"],"privileges":["all"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/tbw", r#"{"password":"tbw-password-1","roles":["tbw"]}"#),
        ("PUT", "/_security/role/tbo", r#"{"indices":[{"names":["tb-*"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/user/tbo", r#"{"password":"tbo-password-1","roles":["tbo"]}"#),
    ])
    .await;
    // The operator's documents type nothing on the record; the restricted writer's do.
    let (s, v) = call(&c, "PUT", "/tb-a/_doc/o0", r#"{"tenant":"a","by_operator":"x"}"#, Some("tbo")).await;
    assert_eq!(s, 201, "{}", v.to_json());
    assert_eq!(typed("tb-a"), "", "an operator's document");
    let (s, v) = call(&c, "PUT", "/tb-a/_doc/w", r#"{"tenant":"a","note":"w","level":"1"}"#, Some("tbw")).await;
    assert_eq!(s, 201, "a field no restriction names yet: {}", v.to_json());
    assert_eq!(typed("tb-a"), "level,level.keyword,note,note.keyword", "what the writer's document typed");
    let (s, v) = call(&c, "PUT", "/tb-rt/_doc/w", r#"{"tenant":"a","rlevel":"1"}"#, Some("tbw")).await;
    assert_eq!(s, 201, "{}", v.to_json());
    assert_eq!(typed("tb-rt"), "rlevel", "a runtime field the writer's document typed");
    for (id, level) in [("l3", 3), ("l10", 10), ("l40", 40)] {
        for i in ["tb-a", "tb-rt"] {
            let (s, v) = call(&c, "PUT", &format!("/{i}/_doc/{id}"), &format!(r#"{{"tenant":"a","note":"{id}","level":{level},"rlevel":{level}}}"#), None).await;
            assert_eq!(s, 201, "{}", v.to_json());
        }
    }
    // It stays with the index: stored with it, and copied to an index made from its mapping.
    let stored = c.state().metadata.indices["tb-a"].to_json();
    let loaded = search_es::meta::IndexMeta::from_json_in("tb-a", &stored, Default::default()).unwrap();
    assert_eq!(loaded.typed_by_restricted, c.state().metadata.indices["tb-a"].typed_by_restricted, "the record, stored and read again");
    set_up(&c, &[("PUT", "/tb-a/_settings", r#"{"index.blocks.write":true}"#), ("POST", "/tb-a/_clone/tb-c", ""), ("PUT", "/tb-a/_settings", r#"{"index.blocks.write":false}"#)]).await;
    assert_eq!(typed("tb-c"), typed("tb-a"), "a clone has what its source's mapping was typed by");

    // Roles made after the write, each naming what the writer typed: every one reads nothing.
    let later: &[(&str, &str, &str)] = &[
        ("a range, a string bound", "tb-a", r#"{"range":{"level":{"lte":"5"}}}"#),
        ("a negated range", "tb-a", r#"{"bool":{"must_not":{"range":{"level":{"gt":"5"}}}}}"#),
        ("a negated exists", "tb-a", r#"{"bool":{"must_not":{"exists":{"field":"level"}}}}"#),
        ("a term on its sub-field", "tb-a", r#"{"bool":{"must_not":{"term":{"level.keyword":"40"}}}}"#),
        ("a query_string over every field", "tb-a", r#"{"bool":{"must_not":{"query_string":{"query":"40"}}}}"#),
        ("a pattern that reaches it", "tb-a", r#"{"bool":{"must_not":{"multi_match":{"query":"40","fields":["lev*"]}}}}"#),
        ("a term on the runtime field", "tb-rt", r#"{"bool":{"must_not":{"term":{"rlevel":"40"}}}}"#),
        ("a clone's field", "tb-c", r#"{"range":{"level":{"lte":"5"}}}"#),
    ];
    for (n, (what, index, restriction)) in later.iter().enumerate() {
        let u = format!("tbr{n}");
        set_up(&c, &[
            ("PUT", &format!("/_security/role/{u}"), &format!(r#"{{"indices":[{{"names":["{index}"],"privileges":["read"],"query":{restriction}}}]}}"#)),
            ("PUT", &format!("/_security/user/{u}"), &format!(r#"{{"password":"{u}-password-1","roles":["{u}"]}}"#)),
            ("POST", &format!("/{index}/_refresh"), ""),
        ])
        .await;
        let (s, v) = call(&c, "POST", &format!("/{index}/_count"), MATCH_ALL, Some(&u)).await;
        assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(0), "{what}: a role made after reads {s} {}", v.to_json());
    }
    // A restriction on a field nobody under a restriction typed reads as written.
    set_up(&c, &[
        ("PUT", "/_security/role/tbt", r#"{"indices":[{"names":["tb-a"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/tbt", r#"{"password":"tbt-password-1","roles":["tbt"]}"#),
    ])
    .await;
    let (s, v) = call(&c, "POST", "/tb-a/_count", MATCH_ALL, Some("tbt")).await;
    assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(5), "a role on the operator's field: {s} {}", v.to_json());

    // Stating the type is a mapping update, a caller's that reads every document: the same
    // body is refused for one under a restriction, and for the operator it takes the field
    // (and its sub-field) off the record. The restriction then reads the field as mapped.
    const LEVEL: &str = r#"{"properties":{"level":{"type":"text","fields":{"keyword":{"type":"keyword","ignore_above":256}}}}}"#;
    let before = (fingerprint(&c, "tb-a"), typed("tb-a"));
    let version = c.state().metadata.indices["tb-a"].mapping_version;
    let r = call(&c, "PUT", "/tb-a/_mapping", LEVEL, Some("tbw")).await;
    assert!(refused(&r) && (fingerprint(&c, "tb-a"), typed("tb-a")) == before, "a restricted caller states the type: {} {}", r.0, r.1.to_json());
    let (s, v) = call(&c, "PUT", "/tb-a/_mapping", LEVEL, Some("tbo")).await;
    assert_eq!(s, 200, "the operator states the type: {}", v.to_json());
    assert_eq!(typed("tb-a"), "note,note.keyword", "the stated field is off the record");
    // The mapping is as it was, and its version moved: a follower copies the record when it does.
    assert_eq!(c.state().metadata.indices["tb-a"].mapping_version, version + 1, "stating a type moves the mapping version");
    let (s, v) = call(&c, "POST", "/tb-a/_search", MATCH_ALL, Some("tbr0")).await;
    let t = v.to_json();
    assert!(s == 200 && ["l3", "l10", "l40"].iter().all(|n| t.contains(&format!(r#""note":"{n}""#))), "the range reads the field as the operator left it mapped: {s} {t}");

    // A field mapped as the restriction's own string says is no writer's choice: not recorded.
    set_up(&c, &[("PUT", "/tb-lit", "{}")]).await;
    let (s, v) = call(&c, "PUT", "/tb-lit/_doc/w?refresh=true", r#"{"tenant":"a"}"#, Some("tbw")).await;
    assert_eq!(s, 201, "{}", v.to_json());
    assert_eq!(typed("tb-lit"), "", "a field typed by the restriction's literal");

    // A restricted user's own key that only writes is still that user's: its owner's roles
    // restrict it, so it types no field a restriction names.
    set_up(&c, &[
        ("PUT", "/tb-key", "{}"),
        ("PUT", "/_security/role/tbk", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["tb-key"],"privileges":["all"],"query":{"range":{"level":{"lte":5}}}}]}"#),
        ("PUT", "/_security/user/tbk", r#"{"password":"tbk-password-1","roles":["tbk"]}"#),
    ])
    .await;
    let (s, v) = call(&c, "POST", "/_security/api_key", r#"{"name":"writes","role_descriptors":{"w":{"indices":[{"names":["tb-key"],"privileges":["index","auto_configure"]}]}}}"#, Some("tbk")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let mut req = EsRequest::json("PUT", "/tb-key/_doc/w", r#"{"level":"1"}"#.to_string());
    req.headers.push(("Authorization".into(), format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap_or_default())));
    let r = search_es::handle(&c, req).await;
    let r = (r.status, parse(&r.body).ok().flatten().unwrap_or(Value::Null));
    assert!(refused(&r), "a restricted user's write-only key maps the restriction's field: {} {}", r.0, r.1.to_json());

    // A lazy rollover is its asker's: after the operator asks for one, a restricted writer's
    // next document performs it, as on Elasticsearch, though the old index holds a field
    // beyond its template (which the writer's own rollover request may not leave behind).
    set_up(&c, &[
        ("PUT", "/_index_template/tb-ds", r#"{"index_patterns":["tb-ds-*"],"data_stream":{},"priority":500,"template":{"mappings":{"properties":{"tenant":{"type":"keyword"}}}}}"#),
        ("PUT", "/_data_stream/tb-ds-a", ""),
        ("POST", "/tb-ds-a/_doc", r#"{"@timestamp":"2026-01-01T00:00:00Z","tenant":"a","extra":"x"}"#),
    ])
    .await;
    let (s, v) = call(&c, "POST", "/tb-ds-a/_doc", r#"{"@timestamp":"2026-01-01T00:00:01Z","tenant":"a"}"#, Some("tbw")).await;
    assert_eq!(s, 201, "a restricted writer's document before: {}", v.to_json());
    let r = call(&c, "POST", "/tb-ds-a/_rollover", "", Some("tbw")).await;
    assert!(refused(&r), "the writer's own rollover of an index beyond its template: {} {}", r.0, r.1.to_json());
    set_up(&c, &[("POST", "/tb-ds-a/_rollover?lazy=true", "")]).await;
    let (s, v) = call(&c, "POST", "/tb-ds-a/_doc", r#"{"@timestamp":"2026-01-01T00:00:02Z","tenant":"a"}"#, Some("tbw")).await;
    assert_eq!(s, 201, "a restricted writer's document after the operator's lazy rollover: {}", v.to_json());
    assert_eq!(c.state().metadata.data_streams["tb-ds-a"].indices.len(), 2, "the document performed the rollover");
}

/// The one-time seed of that record (`invariant::seed_typed_by_restricted`): the fields
/// #2838's keyword exception may have typed while it was live are marked, and only those.
#[tokio::test]
async fn the_fields_the_keyword_exception_may_have_typed_are_marked_once() {
    use search_es::xpack::security::invariant::seed_typed_by_restricted;
    let c = Cluster::in_memory("inv-seed").await;
    const CLS: &str = r#"{"properties":{"cls":{"type":"keyword"}}}"#;
    const NOT_SECRET: &str = r#"{"bool":{"must_not":{"term":{"cls":"secret"}}}}"#;
    let writers = |names: &str| format!(r#"{{"indices":[{{"names":[{names}],"privileges":["all"],"query":{NOT_SECRET}}}]}}"#);
    set_up(&c, &[
        // As the exception left it: a plain keyword, mapped after the index was made, where
        // the index's own rules make text, and writers under the restriction.
        ("PUT", "/sd-shared", "{}"),
        ("PUT", "/sd-shared/_mapping", CLS),
        // The same field with no writer under the restriction: nobody could have typed it.
        ("PUT", "/sd-ro", "{}"),
        ("PUT", "/sd-ro/_mapping", CLS),
        // Stated by the index's template.
        ("PUT", "/_index_template/sd-tpl", &format!(r#"{{"index_patterns":["sd-tpl-*"],"priority":500,"template":{{"mappings":{CLS}}}}}"#)),
        ("PUT", "/sd-tpl-1", "{}"),
        ("PUT", "/sd-tpl-1/_mapping", r#"{"properties":{"more":{"type":"keyword"}}}"#),
        // Made with its mapping and never changed.
        ("PUT", "/sd-v1", &format!(r#"{{"mappings":{CLS}}}"#)),
        // An index whose own rules make a plain keyword of the string.
        ("PUT", "/sd-same", r#"{"mappings":{"dynamic_templates":[{"s":{"match_mapping_type":"string","mapping":{"type":"keyword"}}}]}}"#),
        ("PUT", "/sd-same/_mapping", CLS),
        ("PUT", "/_security/role/sdw", &writers(r#""sd-shared","sd-tpl-*","sd-v1","sd-same","sd-back""#)),
        ("PUT", "/_security/user/sdw", r#"{"password":"sdw-password-1","roles":["sdw"]}"#),
        ("PUT", "/_security/role/sdr", &format!(r#"{{"indices":[{{"names":["sd-*"],"privileges":["read"],"query":{NOT_SECRET}}}]}}"#)),
        ("PUT", "/_security/user/sdr", r#"{"password":"sdr-password-1","roles":["sdr"]}"#),
    ])
    .await;
    for i in ["sd-shared", "sd-ro", "sd-tpl-1", "sd-v1", "sd-same"] {
        set_up(&c, &[("PUT", &format!("/{i}/_doc/open?refresh=true"), r#"{"cls":"public"}"#), ("PUT", &format!("/{i}/_doc/sec?refresh=true"), r#"{"cls":"secret"}"#)]).await;
    }
    let counts = |user: &'static str| {
        let c = &c;
        async move {
            let mut out = Vec::new();
            for i in ["sd-shared", "sd-ro", "sd-tpl-1", "sd-v1", "sd-same"] {
                out.push(call(c, "POST", &format!("/{i}/_count"), MATCH_ALL, Some(user)).await.1.get("count").and_then(Value::as_i64).unwrap_or(-1));
            }
            out
        }
    };
    assert_eq!(counts("sdr").await, [1, 1, 1, 1, 1], "the reader before the seed");
    let (uuid, version) = (c.state().metadata.indices["sd-shared"].uuid.clone(), c.state().metadata.indices["sd-shared"].mapping_version);
    let marked = seed_typed_by_restricted(&c).await.unwrap();
    assert_eq!(marked, [(uuid, "cls".to_string())], "what the seed marks: the index's uuid and the field's path");
    // With the mapping's version: a follower copies the record when it moves.
    assert_eq!(c.state().metadata.indices["sd-shared"].mapping_version, version + 1, "the seed's mark moves the mapping version");
    assert_eq!(counts("sdr").await, [0, 1, 1, 1, 1], "the reader after: nothing of the marked index");
    // Once: the operator's re-put takes the field off the record, and the seed doesn't run again.
    assert!(seed_typed_by_restricted(&c).await.unwrap().is_empty(), "a second run");
    set_up(&c, &[("PUT", "/sd-shared/_mapping", CLS)]).await;
    assert!(seed_typed_by_restricted(&c).await.unwrap().is_empty() && c.state().metadata.indices["sd-shared"].typed_by_restricted.is_empty(), "after the operator's re-put");
    assert_eq!(counts("sdr").await, [1, 1, 1, 1, 1], "the reader once the operator stated the type");

    // An index a restore brings back from a snapshot taken before the seed ran comes back as
    // the snapshot has it, with no mark: the restore seeds it. One from a later snapshot was
    // there when the seed ran, or made after the exception was gone.
    set_up(&c, &[
        ("PUT", "/sd-back", "{}"),
        ("PUT", "/sd-back/_mapping", CLS),
        ("PUT", "/sd-back/_doc/open?refresh=true", r#"{"cls":"public"}"#),
        ("PUT", "/sd-back/_doc/sec?refresh=true", r#"{"cls":"secret"}"#),
    ])
    .await;
    let back = c.state().metadata.indices["sd-back"].uuid.clone();
    let restored = |snapshot_ms: i64| {
        let c = &c;
        async move { c.update(|st| Ok(search_es::xpack::security::invariant::seed_restored(c, st, &[("sd-back".to_string(), "sd-back".to_string())], snapshot_ms))).await.unwrap() }
    };
    assert!(restored(i64::MAX).await.is_empty(), "a snapshot taken after the seed ran");
    assert_eq!(call(&c, "POST", "/sd-back/_count", MATCH_ALL, Some("sdr")).await.1.get("count").and_then(Value::as_i64), Some(1));
    assert_eq!(restored(0).await, [(back, "cls".to_string())], "a snapshot taken before the seed ran");
    assert_eq!(call(&c, "POST", "/sd-back/_count", MATCH_ALL, Some("sdr")).await.1.get("count").and_then(Value::as_i64), Some(0), "the reader of the restored index");
    // A marked field moves the mapping's version with it: a follower copies the record then.
    assert!(c.state().metadata.indices["sd-back"].mapping_version > 2, "the seed's mark moves the mapping version");

    // Restored under another name: the writers' role names the old one, so the restore
    // asks under the name the index had in the snapshot too.
    set_up(&c, &[
        ("PUT", "/arch-back", "{}"),
        ("PUT", "/arch-back/_mapping", CLS),
        ("PUT", "/_security/role/sdar", &format!(r#"{{"indices":[{{"names":["arch-*"],"privileges":["read"],"query":{NOT_SECRET}}}]}}"#)),
    ])
    .await;
    let arch = c.state().metadata.indices["arch-back"].uuid.clone();
    let renamed = |was: &'static str| {
        let c = &c;
        async move { c.update(|st| Ok(search_es::xpack::security::invariant::seed_restored(c, st, &[("arch-back".to_string(), was.to_string())], 0))).await.unwrap() }
    };
    assert!(renamed("arch-back").await.is_empty(), "no writer under a restriction reaches the new name");
    assert_eq!(renamed("sd-shared").await, [(arch, "cls".to_string())], "restored from an index its restricted writers wrote to");
}

/// Ways around the record and the literal's mapping (review 4 of #2796): a writer's own key
/// that names the field (M1), a write's own template for the field's parent (M2), a later
/// restriction that reads a recorded field through a script (M3), and a copy of the mapping
/// that left the record behind (L1).
#[tokio::test]
async fn the_record_holds_against_a_writers_own_key_a_parents_template_and_a_script() {
    let c = Cluster::in_memory("inv-r4").await;
    let typed = |i: &str| c.state().metadata.indices[i].typed_by_restricted.iter().cloned().collect::<Vec<_>>().join(",");
    let count = |index: &'static str, user: &'static str| {
        let c = &c;
        async move {
            assert!(call(c, "POST", &format!("/{index}/_refresh"), "", None).await.0 < 300);
            let (s, v) = call(c, "POST", &format!("/{index}/_count"), MATCH_ALL, Some(user)).await;
            (s, v.get("count").and_then(Value::as_i64).unwrap_or(-1))
        }
    };
    const TENANT: &str = r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"}}}}"#;

    // M1. The writer reads under `term tenant a` and may make keys. No role names `level`.
    set_up(&c, &[
        ("PUT", "/kl-key", TENANT),
        ("PUT", "/kl-role", TENANT),
        ("PUT", "/_security/role/klw", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["kl-*"],"privileges":["all"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/klw", r#"{"password":"klw-password-1","roles":["klw"]}"#),
        // An operator's role names `level` as a string on one of the two indices.
        ("PUT", "/_security/role/klo", r#"{"indices":[{"names":["kl-role"],"privileges":["read"],"query":{"term":{"level":"x"}}}]}"#),
    ])
    .await;
    // Its own key names `level` as a string: a restriction's literal, which it wrote itself.
    for index in ["kl-key", "kl-role"] {
        let (s, v) = call(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"mine-{index}","role_descriptors":{{"r":{{"indices":[{{"names":["{index}"],"privileges":["read"],"query":{{"term":{{"level":"y"}}}}}}]}}}}}}"#), Some("klw")).await;
        assert_eq!(s, 200, "the writer's own key: {}", v.to_json());
        let (s, v) = call(&c, "PUT", &format!("/{index}/_doc/w"), r#"{"tenant":"a","level":"1"}"#, Some("klw")).await;
        assert_eq!(s, 201, "the writer's document into {index}: {}", v.to_json());
    }
    // Mapped as the literal says in both, and recorded where only the writer's key says it.
    assert_eq!(typed("kl-key"), "level,level.keyword", "a field only the writer's own key names as a string");
    assert_eq!(typed("kl-role"), "", "a field an operator's role names as a string, and the writer's key the same way");
    for (id, level) in [("l3", 3), ("l10", 10), ("l40", 40)] {
        set_up(&c, &[("PUT", &format!("/kl-key/_doc/{id}"), &format!(r#"{{"tenant":"a","note":"{id}","level":{level}}}"#))]).await;
    }
    set_up(&c, &[
        ("PUT", "/_security/role/kll", r#"{"indices":[{"names":["kl-key"],"privileges":["read"],"query":{"range":{"level":{"lte":"5"}}}}]}"#),
        ("PUT", "/_security/user/kll", r#"{"password":"kll-password-1","roles":["kll"]}"#),
    ])
    .await;
    assert_eq!(count("kl-key", "kll").await, (200, 0), "a role made later, on the field the writer's key kept off the record");

    // L1. A copy of the mapping by `_create_from` keeps the record.
    set_up(&c, &[("POST", "/_create_from/kl-key/kl-cf", "")]).await;
    assert_eq!(typed("kl-cf"), "level,level.keyword", "the record of an index made from another's mapping");
    assert!(c.state().metadata.indices["kl-cf"].mapping_version > 1, "and its mapping version moved with the record");

    // M2. The operator's mapping has a template that makes an object nested, for a name no
    // document has. A bulk item's own `dynamic_templates` names it for the field's parent.
    set_up(&c, &[
        ("PUT", "/pn", r#"{"mappings":{"dynamic_templates":[{"nest":{"match":"zz_never","match_mapping_type":"object","mapping":{"type":"nested"}}}],"properties":{"tenant":{"type":"keyword"}}}}"#),
        ("PUT", "/_security/role/pnw", r#"{"indices":[{"names":["pn"],"privileges":["all"],"query":{"bool":{"must_not":{"term":{"meta.cls":"secret"}}}}}]}"#),
        ("PUT", "/_security/user/pnw", r#"{"password":"pnw-password-1","roles":["pnw"]}"#),
    ])
    .await;
    let before = fingerprint(&c, "pn");
    let hinted = "{\"index\":{\"_index\":\"pn\",\"_id\":\"w\",\"dynamic_templates\":{\"meta\":\"nest\"}}}\n{\"tenant\":\"a\",\"meta\":{\"cls\":\"x\"}}\n";
    let (s, v) = call(&c, "POST", "/_bulk", hinted, Some("pnw")).await;
    let t = v.to_json();
    assert!(s == 200 && v.get("errors").and_then(Value::as_bool) == Some(true) && t.contains("document restriction") && fingerprint(&c, "pn") == before, "a write that makes the named field's parent nested: {s} {t}");
    let (s, v) = call(&c, "POST", "/_bulk", &hinted.replace(r#","dynamic_templates":{"meta":"nest"}"#, ""), Some("pnw")).await;
    assert!(s == 200 && v.get("errors").and_then(Value::as_bool) == Some(false), "the same item with no template of its own: {s} {}", v.to_json());
    let mapped = call(&c, "GET", "/pn/_mapping", "", None).await.1.to_json();
    assert!(mapped.contains(r#""meta":{"properties":{"cls":{"type":"text""#), "the parent the index's own rules make: {mapped}");

    // M3. A runtime field of the operator's reads `visibility` by a script. No restriction
    // names it when the writer's document types `visibility`; the roles come after.
    const SCRIPTED: &str = r#"{"settings":{"index.mapping.ignore_malformed":true},"mappings":{"runtime":{"is_secret":{"type":"boolean","script":{"source":"emit(doc.containsKey('visibility.keyword') && doc['visibility.keyword'].size() > 0 && doc['visibility.keyword'].value == 'secret')"}}},"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"}}}}"#;
    set_up(&c, &[
        ("PUT", "/rs-wr", SCRIPTED),
        ("PUT", "/rs-op", SCRIPTED),
        ("PUT", "/_security/role/rsw", r#"{"indices":[{"names":["rs-*"],"privileges":["all"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/rsw", r#"{"password":"rsw-password-1","roles":["rsw"]}"#),
    ])
    .await;
    let (s, v) = call(&c, "PUT", "/rs-wr/_doc/w", r#"{"tenant":"a","visibility":1}"#, Some("rsw")).await;
    assert_eq!(s, 201, "the writer's document, before any restriction names the runtime field: {}", v.to_json());
    assert_eq!(typed("rs-wr"), "visibility");
    for index in ["rs-wr", "rs-op"] {
        set_up(&c, &[
            ("PUT", &format!("/{index}/_doc/open"), r#"{"tenant":"a","note":"open","visibility":"public"}"#),
            ("PUT", &format!("/{index}/_doc/sec"), r#"{"tenant":"a","note":"sec","visibility":"secret"}"#),
        ])
        .await;
    }
    let later: &[(&str, &str)] = &[
        ("rsr0", r#"{"bool":{"must_not":{"term":{"is_secret":true}}}}"#),
        ("rsr1", r#"{"bool":{"must_not":{"script":{"script":"doc.containsKey('visibility.keyword') && doc['visibility.keyword'].size() > 0 && doc['visibility.keyword'].value == 'secret'"}}}}"#),
    ];
    for (user, restriction) in later {
        set_up(&c, &[
            ("PUT", &format!("/_security/role/{user}"), &format!(r#"{{"indices":[{{"names":["rs-*"],"privileges":["read"],"query":{restriction}}}]}}"#)),
            ("PUT", &format!("/_security/user/{user}"), &format!(r#"{{"password":"{user}-password-1","roles":["{user}"]}}"#)),
        ])
        .await;
    }
    for user in ["rsr0", "rsr1"] {
        assert_eq!(count("rs-op", user).await, (200, 1), "{user}: where the operator wrote first, the restriction reads as written");
        assert_eq!(count("rs-wr", user).await, (200, 0), "{user}: where a restricted writer typed the field its script reads");
    }
}

/// A restore over a closed index replaces it: a delete of the one that was there, by a
/// delete's rule. A caller refused the delete closed the operator's index (closing is
/// anyone's) and restored a bare index over it, and the operator's mapping was gone (review
/// 5 of #2796, H1).
#[tokio::test]
async fn a_restore_over_a_closed_index_is_a_delete_of_the_index_it_replaces() {
    let mut cfg = search_es::ClusterConfig::new("inv-sx");
    cfg.unsealed_secrets = true;
    cfg.node_settings.push(("path.repo".into(), "/repo".into()));
    let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    const NOT_TOP: &str = r#"{"bool":{"must_not":{"term":{"cls":"top secret"}}}}"#;
    // The operator states `cls` as a keyword by hand: the term compares whole values.
    const CLS: &str = r#"{"mappings":{"properties":{"cls":{"type":"keyword"},"note":{"type":"keyword"}}}}"#;
    set_up(&c, &[
        ("PUT", "/_security/role/sxq", &format!(r#"{{"cluster":["all"],"indices":[{{"names":["sx*"],"privileges":["all"],"query":{NOT_TOP}}}]}}"#)),
        ("PUT", "/_security/user/sxq", r#"{"password":"sxq-password-1","roles":["sxq"]}"#),
        ("PUT", "/_security/role/sxr", &format!(r#"{{"indices":[{{"names":["sx*"],"privileges":["read"],"query":{NOT_TOP}}}]}}"#)),
        ("PUT", "/_security/user/sxr", r#"{"password":"sxr-password-1","roles":["sxr"]}"#),
        ("PUT", "/_security/role/sxo", r#"{"cluster":["all"],"indices":[{"names":["sx*"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/user/sxo", r#"{"password":"sxo-password-1","roles":["sxo"]}"#),
        ("PUT", "/sx-1", CLS),
        ("PUT", "/sx-op", CLS),
        ("PUT", "/sx-plain", "{}"),
        ("PUT", "/sx-1/_doc/open?refresh=true", r#"{"cls":"public","note":"open"}"#),
        ("PUT", "/sx-1/_doc/sec?refresh=true", r#"{"cls":"top secret","note":"sec"}"#),
        ("PUT", "/_snapshot/r1", r#"{"type":"fs","settings":{"location":"loc1"}}"#),
    ])
    .await;
    let reader = |index: &'static str| {
        let c = &c;
        async move {
            let (s, v) = call(c, "POST", &format!("/{index}/_search"), MATCH_ALL, Some("sxr")).await;
            let t = v.to_json();
            let saw: Vec<&str> = ["open", "sec"].into_iter().filter(|n| t.contains(&format!(r#""note":"{n}""#))).collect();
            format!("{s} {}", saw.join(","))
        }
    };
    let over = |index: &'static str, user: &'static str| {
        let c = &c;
        async move { call(c, "POST", "/_snapshot/r1/b/_restore?wait_for_completion=true", &format!(r#"{{"indices":"sx-bare","rename_pattern":"sx-bare","rename_replacement":"{index}"}}"#), Some(user)).await }
    };
    assert_eq!(reader("sx-1").await, "200 open", "the reader before");
    // The caller under the restriction may not delete the operator's index.
    let r = call(&c, "DELETE", "/sx-1", "", Some("sxq")).await;
    assert!(refused(&r), "the delete: {} {}", r.0, r.1.to_json());
    // It makes a bare index, snapshots it, closes the operator's index, and restores over it.
    let (s, v) = call(&c, "PUT", "/sx-bare", "", Some("sxq")).await;
    assert_eq!(s, 200, "a bare index: {}", v.to_json());
    let (s, v) = call(&c, "PUT", "/_snapshot/r1/b?wait_for_completion=true", r#"{"indices":"sx-bare","include_global_state":false}"#, Some("sxq")).await;
    assert_eq!(s, 200, "a snapshot of it: {}", v.to_json());
    let (s, v) = call(&c, "POST", "/sx-1/_close", "", Some("sxq")).await;
    assert_eq!(s, 200, "closing is anyone's: {}", v.to_json());
    let before = (fingerprint(&c, "sx-1"), c.state().metadata.indices["sx-1"].uuid.clone());
    let r = over("sx-1", "sxq").await;
    assert!(refused(&r) && r.1.to_json().contains("replaces an index"), "a restore over the operator's closed index: {} {}", r.0, r.1.to_json());
    assert_eq!((fingerprint(&c, "sx-1"), c.state().metadata.indices["sx-1"].uuid.clone()), before, "the refused restore replaced nothing");
    set_up(&c, &[("POST", "/sx-1/_open", "")]).await;
    assert_eq!(reader("sx-1").await, "200 open", "the reader after");
    // Over a closed index its templates alone make again as it was, the same restore goes
    // through, as that index's delete does.
    set_up(&c, &[("POST", "/sx-plain/_close", "")]).await;
    let (s, v) = over("sx-plain", "sxq").await;
    assert_eq!(s, 200, "a restore over a closed index the templates make again: {}", v.to_json());
    // And the operator restores over what it likes.
    set_up(&c, &[("POST", "/sx-op/_close", "")]).await;
    let (s, v) = over("sx-op", "sxo").await;
    assert_eq!(s, 200, "the operator's restore over its own closed index: {}", v.to_json());
}

fn sources() -> Vec<(String, String)> {
    fn walk(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push((p.to_string_lossy().replace('\\', "/"), std::fs::read_to_string(&p).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
    out
}

/// The invariant is kept where the state is committed, so it holds for a change only if the
/// change is committed there. The cluster state has one writer, `Cluster::update`, and the
/// check runs in it before the state is saved. A second writer fails here.
#[test]
fn the_cluster_state_is_committed_in_one_place_behind_the_check() {
    let writers: Vec<String> = sources().into_iter().filter(|(_, text)| text.contains("self.state.write()") || text.contains(".state.write() =")).map(|(p, _)| p).collect();
    assert!(writers.len() == 1 && writers[0].ends_with("src/cluster.rs"), "the cluster state is written in {writers:?}");
    let cluster = sources().into_iter().find(|(p, _)| p.ends_with("src/cluster.rs")).unwrap().1;
    assert_eq!(cluster.matches(".state.write()").count(), 1, "cluster.rs writes the state once");
    let update = &cluster[cluster.find("pub async fn update<R>").expect("Cluster::update")..];
    let (check, save, publish) = (update.find("invariant::check(self, &self.state(), &next)?"), update.find("self.store.save("), update.find("*self.state.write() = "));
    assert!(matches!((check, save, publish), (Some(c), Some(s), Some(p)) if c < s && s < p), "Cluster::update checks the invariant, then saves, then publishes: {check:?} {save:?} {publish:?}");
}

/// The paths that make an index out of another: a shrink, a split, a downsample, a rollup
/// job's index and a transform's destination. Each makes its index with mappings of its
/// own, never what the templates alone make, so by a caller under a restriction that reaches
/// the new index's name each is refused and makes nothing; the same request for a name no
/// restriction reaches goes through, and so does the operator's. The source is one the
/// caller reads whole, so nothing older than the check refuses first (a resize or a
/// downsample of an index its caller reads under a restriction is refused before it runs).
/// A follow is the same rule, in `search-server/tests/follow.rs` (it needs a leader).
#[tokio::test]
async fn an_index_made_from_another_is_made_under_the_check() {
    let c = Cluster::in_memory("inv-made").await;
    let blocked = r#"{"index.blocks.write":true}"#;
    set_up(&c, &[
        // `lvr` reads `lvo-*` whole and `lvr-*` under a restriction; `lvo` is the operator.
        ("PUT", "/_security/role/lvr", &format!(r#"{{"cluster":["all"],"indices":[{{"names":["lvo-*"],"privileges":["all"]}},{{"names":["lvr-*"],"privileges":["all"],"query":{NOT_FLAGGED}}}]}}"#)),
        ("PUT", "/_security/user/lvr", r#"{"password":"lvr-password-1","roles":["lvr"]}"#),
        ("PUT", "/_security/role/lvo", r#"{"cluster":["all"],"indices":[{"names":["lvo-*","lvr-*"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/user/lvo", r#"{"password":"lvo-password-1","roles":["lvo"]}"#),
        ("PUT", "/lvo-s", r#"{"settings":{"number_of_shards":2},"mappings":{"properties":{"@timestamp":{"type":"date"},"tenant":{"type":"keyword"},"note":{"type":"keyword"},"flag":{"type":"keyword"},"n":{"type":"long"}}}}"#),
        ("PUT", "/lvo-s/_doc/a?refresh=true", r#"{"@timestamp":"2026-01-01T00:10:00Z","tenant":"a","note":"a-only","flag":"no","n":1}"#),
        ("PUT", "/lvo-s/_doc/b?refresh=true", r#"{"@timestamp":"2026-01-01T00:20:00Z","tenant":"b","note":"b-only","flag":"yes","n":2}"#),
        ("PUT", "/lvo-s/_settings", blocked),
        // A time series index, to downsample.
        (
            "PUT",
            "/lvo-ts",
            r#"{"settings":{"index.mode":"time_series","index.routing_path":["tenant"],"index.time_series.start_time":"2026-01-01T00:00:00Z","index.time_series.end_time":"2026-01-02T00:00:00Z"},"mappings":{"properties":{"@timestamp":{"type":"date"},"tenant":{"type":"keyword","time_series_dimension":true},"v":{"type":"double","time_series_metric":"gauge"}}}}"#,
        ),
        ("POST", "/lvo-ts/_doc?refresh=true", r#"{"@timestamp":"2026-01-01T00:10:00Z","tenant":"a","v":1.5}"#),
        ("PUT", "/lvo-ts/_settings", blocked),
        // Rollup jobs are made only where rollups are in use: an index that says it holds some.
        ("PUT", "/lvo-rolled-before", r#"{"mappings":{"_meta":{"_rollup":{}}}}"#),
    ])
    .await;
    let rollup = |index: &str| format!(r#"{{"index_pattern":"lvo-s","rollup_index":"{index}","cron":"0 0 0 1 1 ? 2099","page_size":10,"groups":{{"date_histogram":{{"field":"@timestamp","fixed_interval":"1h"}}}},"metrics":[{{"field":"n","metrics":["max"]}}]}}"#);
    let transform = |index: &str| format!(r#"{{"source":{{"index":"lvo-s"}},"dest":{{"index":"{index}"}},"pivot":{{"group_by":{{"t":{{"terms":{{"field":"tenant"}}}}}},"aggregations":{{"n":{{"max":{{"field":"n"}}}}}}}}}}"#);
    // (the path, the requests that make index `{t}` by it: the last is the one that makes it)
    #[allow(clippy::type_complexity)]
    let paths: Vec<(&str, Vec<(&str, String, Box<dyn Fn(&str) -> String>)>)> = vec![
        ("a shrink", vec![("PUT", "/lvo-s/_shrink/{t}".into(), Box::new(|_| String::new()))]),
        ("a split", vec![("PUT", "/lvo-s/_split/{t}".into(), Box::new(|_| r#"{"settings":{"index.number_of_shards":4}}"#.to_string()))]),
        ("a downsample", vec![("POST", "/lvo-ts/_downsample/{t}".into(), Box::new(|_| r#"{"fixed_interval":"1h"}"#.to_string()))]),
        ("a rollup job's index", vec![("PUT", "/_rollup/job/{t}".into(), Box::new(move |t| rollup(t)))]),
        ("a transform's destination", vec![("PUT", "/_transform/{t}".into(), Box::new(move |t| transform(t))), ("POST", "/_transform/{t}/_start".into(), Box::new(|_| String::new()))]),
    ];
    let exists = |index: String| {
        let c = &c;
        async move { call(c, "GET", &format!("/{index}"), "", None).await.0 == 200 }
    };
    let mut wrong = Vec::new();
    for (n, (what, requests)) in paths.iter().enumerate() {
        // (who asks, the index, whether it is made)
        for (who, index, made) in [("lvr", format!("lvr-made{n}"), false), ("lvr", format!("lvo-made{n}"), true), ("lvo", format!("lvr-by-op{n}"), true)] {
            let mut last = (0, Value::Null);
            for (method, uri, body) in requests {
                last = call(&c, method, &uri.replace("{t}", &index), &body(&index), Some(who)).await;
                if last.0 >= 300 {
                    break;
                }
            }
            let there = exists(index.clone()).await;
            // The check's own refusal. A rollup job's put answers it as Elasticsearch
            // answers an index it couldn't make: a 500 with the refusal as its cause.
            let refusal = last.1.to_json().contains("document restriction") && (last.0 == 403 || (last.0 == 500 && what.starts_with("a rollup")));
            let text: String = last.1.to_json().chars().take(260).collect();
            match made {
                false if !refusal || there => wrong.push(format!("{what} into [{index}] by {who} (under a restriction that reaches it): {} {text}; the index is there: {there}", last.0)),
                true if last.0 >= 300 || !there => wrong.push(format!("{what} into [{index}] by {who}: {} {text}; the index is there: {there}", last.0)),
                _ => {}
            }
        }
    }
    assert!(wrong.is_empty(), "{} rows are wrong:\n{}", wrong.len(), wrong.join("\n"));
    // What the restricted caller made where no restriction reaches is the source's own
    // documents, by its own read of them: nothing it couldn't read.
    let (s, v) = call(&c, "POST", "/lvo-made0/_search", MATCH_ALL, Some("lvr")).await;
    assert!(s == 200 && v.to_json().contains("b-only"), "{s} {}", v.to_json());
}

/// The source outside its tests, for [`families_in_source`]: each file's text and the
/// `const`s it sets to a string (a literal, or another const).
struct Scan {
    files: Vec<(String, String)>,
    defined: Vec<std::collections::BTreeMap<String, String>>,
}

impl Scan {
    fn stem(file: &str) -> &str {
        file.trim_end_matches(".rs").trim_end_matches("/mod")
    }

    fn set_to(&self, file: usize, name: &str) -> Option<&str> {
        self.defined[file].get(name).map(String::as_str)
    }

    /// The files a module path names: its last module's (`api_keys::KEYS`), the file's own
    /// parent's for `super`, the file itself for none.
    fn named_in(&self, file: usize, path: &[&str]) -> Vec<usize> {
        let modules: Vec<&str> = path.iter().copied().filter(|s| !matches!(*s, "super" | "crate" | "self")).collect();
        let all = 0..self.files.len();
        match modules.last() {
            Some(m) => all.filter(|f| Self::stem(&self.files[*f].0).split('/').any(|part| part == *m)).collect(),
            None if path.contains(&"super") => {
                let dir: Vec<&str> = Self::stem(&self.files[file].0).split('/').collect();
                let up = path.iter().filter(|s| **s == "super").count().min(dir.len());
                let parent = dir[..dir.len() - up].join("/");
                all.filter(|f| Self::stem(&self.files[*f].0) == parent).collect()
            }
            None => vec![file],
        }
    }

    /// The strings `expr` (a store call's family argument, or what a const is set to) stands
    /// for, as written in `file`: pushed with the file that spells each. An expression that
    /// is no literal and no const (a parameter, a call) is someone else's to name.
    fn value(&self, expr: &str, file: usize, depth: usize, out: &mut Vec<(String, String)>, lost: &mut Vec<String>) {
        let expr = expr.trim().trim_start_matches('&').trim_end_matches(".0").trim_end_matches(".clone(").trim();
        if let Some(l) = expr.strip_prefix('"').and_then(|l| l.strip_suffix('"')) {
            out.push((l.to_string(), self.files[file].0.clone()));
            return;
        }
        let path: Vec<&str> = expr.split("::").collect();
        let name = path.last().copied().unwrap_or_default();
        let constant = name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !constant || depth > 8 || !expr.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':') {
            return;
        }
        // A bare name is the file's own, or one it `use`s.
        let mut places: Vec<usize> = if path.len() > 1 {
            self.named_in(file, &path[..path.len() - 1])
        } else if self.set_to(file, name).is_some() {
            vec![file]
        } else {
            let used = regex::Regex::new(&format!(r"use\s+([\w:]+?)::(?:\{{[^}}]*\b{name}\b[^}}]*\}}|{name}\b)")).unwrap();
            match used.captures(&self.files[file].1) {
                Some(c) => self.named_in(file, &c[1].split("::").collect::<Vec<_>>()),
                None => Vec::new(),
            }
        };
        places.retain(|f| self.set_to(*f, name).is_some());
        if places.is_empty() {
            // Not where its path says: anywhere it is defined, rather than nowhere.
            places = (0..self.files.len()).filter(|f| self.set_to(*f, name).is_some()).collect();
        }
        if places.is_empty() {
            lost.push(format!("{expr} (src/{})", self.files[file].0));
        }
        for f in places {
            if let Some(set_to) = self.set_to(f, name) {
                self.value(set_to, f, depth + 1, out, lost);
            }
        }
    }
}

/// Every x-pack family the source names outside its tests, with the file that spells it,
/// and the names the scan couldn't follow to a string. A family is a string handed to the
/// store (`store::put`, `family_mut`, `xpack.get` and the rest): a literal, a `const`
/// (followed through an alias, a `use` and a module path), the first of a pair of strings,
/// or what a `fn family` answers.
fn families_in_source() -> (std::collections::BTreeMap<String, String>, Vec<String>) {
    use regex::Regex;
    let handed = Regex::new(r"(?:family_mut|store::put|store::remove|store::clear|store::ensure_home)\(\s*[\w.&()]+\s*,\s*([^,)]+)[,)]|xpack\s*\.\s*(?:get|iter|family|family_shared|len)\(\s*([^,)]+)[,)]").unwrap();
    let constant = Regex::new(r#"const\s+([A-Z][A-Z0-9_]*)\s*:\s*(?:&(?:'static\s+)?str\s*=\s*([^;]+);|\(&str,\s*&str\)\s*=\s*\(\s*([^,]+),)"#).unwrap();
    let answers = Regex::new(r"fn family\(&?self\)\s*->\s*&'static str\s*\{").unwrap();
    let literal = Regex::new(r#""([^"]+)""#).unwrap();
    let shaped = Regex::new(r"^[a-z0-9_]+(\.[a-z0-9_]+)*$").unwrap();
    let files: Vec<(String, String)> = sources().into_iter().map(|(p, t)| (p.split("/src/").last().unwrap_or_default().to_string(), t.split("\n#[cfg(test)]\nmod tests {").next().unwrap_or_default().to_string())).collect();
    let defined = files.iter().map(|(_, t)| constant.captures_iter(t).map(|c| (c[1].to_string(), c.get(2).or(c.get(3)).map_or("", |m| m.as_str()).trim().to_string())).collect()).collect();
    let scan = Scan { files, defined };
    let (mut found, mut lost) = (Vec::new(), Vec::new());
    for (n, (file, text)) in scan.files.iter().enumerate() {
        for c in handed.captures_iter(text) {
            scan.value(c.get(1).or(c.get(2)).map_or("", |m| m.as_str()), n, 0, &mut found, &mut lost);
        }
        for m in answers.find_iter(text) {
            let (mut depth, mut end) = (1, text.len());
            for (i, ch) in text[m.end()..].char_indices() {
                depth += (ch == '{') as i32 - (ch == '}') as i32;
                if depth == 0 {
                    end = m.end() + i;
                    break;
                }
            }
            found.extend(literal.captures_iter(&text[m.end()..end]).map(|l| (l[1].to_string(), file.clone())));
        }
    }
    lost.sort();
    lost.dedup();
    (found.into_iter().filter(|(f, _)| shaped.is_match(f)).collect(), lost)
}

/// A new x-pack family can't slip past the invariant: every family the source names has a
/// decision by name in `invariant::FAMILIES` (inert, read by what a restriction may run, or
/// the cluster's own to act by). Without one, a family under an inert prefix (`roll.`,
/// `security.`) was outside the check with nobody having decided, and any other was refused
/// to restricted callers with nobody knowing why. The table is checked against what the
/// check does in `invariant`'s own tests.
#[test]
fn every_x_pack_family_the_code_defines_has_a_decision() {
    use search_es::xpack::security::invariant::{FAMILIES, FamilyClass, family_class, inert_family};
    let (found, lost) = families_in_source();
    assert!(lost.is_empty(), "a family is handed to the store by a name this test can't follow to a string: name it by a `const` of its file (or a literal), or teach `families_in_source`: {lost:?}");
    assert!(found.len() >= 70, "the scan found only {} families: it lost its way", found.len());
    let undecided: Vec<String> = found
        .iter()
        .filter(|(f, _)| family_class(f).is_none())
        .map(|(f, file)| format!("  [{f}] (src/{file}): today {}", if inert_family(f) { "an inert prefix covers it, so the check doesn't see it" } else { "it is in every index's fingerprint, so a caller under a document restriction is refused any change of it" }))
        .collect();
    assert!(
        undecided.is_empty(),
        "{} x-pack families have no decision. Add each to FAMILIES in src/xpack/security/invariant.rs (docs/search/dls-invariant.md, \"x-pack records\") as\n  \
         FamilyClass::Inert: no query, no pipeline's processor and no analyzer reads it, and the cluster acts on no index by it. Also list it in INERT_FAMILIES unless a prefix there covers it.\n  \
         FamilyClass::Read: a query, a pipeline's processor or an analyzer reads it, so a restriction's query may. Leave it out of INERT_FAMILIES.\n  \
         FamilyClass::Denied: the cluster acts on indices by it with its own rights (a lifecycle policy, a stream's routing). Leave it out of INERT_FAMILIES.\n{}",
        undecided.len(),
        undecided.join("\n")
    );
    let gone: Vec<&str> = FAMILIES.iter().map(|(f, _)| *f).filter(|f| !found.contains_key(*f)).collect();
    assert!(gone.is_empty(), "FAMILIES has rows for families the source no longer names (or names in a way `families_in_source` can't follow): {gone:?}");
    // What a restriction's query, or the pipeline of a document it reads, looks up.
    for read in ["inference", "inference_secret", "query_rules", "ingest.geoip_database", "enrich.policy", "ml.trained_model"] {
        assert_eq!(family_class(read), Some(FamilyClass::Read), "{read}");
    }
}

/// A restriction that changed since the last check is the one the next check reads: the
/// records are read once and kept (`named::Sources`), and a kept one must not outlive its record.
#[tokio::test]
async fn a_restriction_changed_since_the_last_check_is_the_one_the_next_check_reads() {
    let c = Cluster::in_memory("inv-again").await;
    let reader = |fields: &[&str]| {
        let entries: Vec<String> = fields.iter().map(|f| format!(r#"{{"names":["ag-1"],"privileges":["read"],"query":{{"range":{{"{f}":{{"lte":5}}}}}}}}"#)).collect();
        format!(r#"{{"indices":[{}]}}"#, entries.join(","))
    };
    set_up(&c, &[
        ("PUT", "/ag-1", "{}"),
        ("PUT", "/_security/role/agw", r#"{"indices":[{"names":["ag-1"],"privileges":["write","auto_configure"]},{"names":["ag-1"],"privileges":["read"],"query":{"term":{"owner":"a"}}}]}"#),
        ("PUT", "/_security/user/agw", r#"{"password":"agw-password-1","roles":["agw"]}"#),
        ("PUT", "/_security/role/agr", &reader(&["role_a"])),
    ])
    .await;
    let (s, key) = call(&c, "POST", "/_security/api_key", r#"{"name":"ag-key","role_descriptors":{"k":{"indices":[{"names":["ag-1"],"privileges":["read"],"query":{"range":{"key_a":{"lte":5}}}}]}}}"#, None).await;
    assert_eq!(s, 200, "{}", key.to_json());
    let key = key.get("id").and_then(Value::as_str).unwrap().to_string();
    let mut n = 0;
    let mut write = |field: &str| {
        n += 1;
        (format!("/ag-1/_doc/{n}"), format!(r#"{{"{field}":"1"}}"#))
    };
    // The check has read every record once: a field nobody names is mapped.
    let (uri, doc) = write("free_0");
    assert_eq!(call(&c, "PUT", &uri, &doc, Some("agw")).await.0, 201);
    for field in ["role_a", "key_a"] {
        let (uri, doc) = write(field);
        let r = call(&c, "PUT", &uri, &doc, Some("agw")).await;
        assert!(refused(&r) && r.1.to_json().contains(field), "[{field}], named: {} {}", r.0, r.1.to_json());
    }
    // (what changes, the request, the field a restriction names now, the field none names any more)
    let key_uri = format!("/_security/api_key/{key}");
    let two = reader(&["role_b", "role_c"]);
    let descriptor = |field: &str| format!(r#"{{"indices":[{{"names":["ag-1"],"privileges":["read"],"query":{{"range":{{"{field}":{{"lte":5}}}}}}}}]}}"#);
    #[allow(clippy::type_complexity)]
    let steps: Vec<(&str, &str, &str, String, Option<&str>, Option<&str>)> = vec![
        ("a role's query names another field", "PUT", "/_security/role/agr", reader(&["role_b"]), Some("role_b"), Some("role_a")),
        ("a role gains an entry", "PUT", "/_security/role/agr", two, Some("role_c"), None),
        ("a role loses an entry", "PUT", "/_security/role/agr", reader(&["role_b"]), Some("role_b"), Some("role_c")),
        ("a key's descriptor names another field", "PUT", key_uri.as_str(), r#"{"role_descriptors":{"k":{"indices":[{"names":["ag-1"],"privileges":["read"],"query":{"range":{"key_b":{"lte":5}}}}]}}}"#.to_string(), Some("key_b"), Some("key_a")),
        ("a key gains a descriptor", "PUT", key_uri.as_str(), format!(r#"{{"role_descriptors":{{"k":{},"k2":{}}}}}"#, descriptor("key_b"), descriptor("key_c")), Some("key_c"), None),
        ("a key loses a descriptor", "PUT", key_uri.as_str(), format!(r#"{{"role_descriptors":{{"k":{}}}}}"#, descriptor("key_b")), Some("key_b"), Some("key_c")),
        ("a role is made", "PUT", "/_security/role/agn", reader(&["role_n"]), Some("role_n"), None),
        ("a role is deleted", "DELETE", "/_security/role/agn", String::new(), None, Some("role_n")),
        ("a key is invalidated", "DELETE", "/_security/api_key", format!(r#"{{"ids":["{key}"]}}"#), None, Some("key_b")),
    ];
    for (what, method, uri, body, named, freed) in &steps {
        set_up(&c, &[(*method, *uri, body.as_str())]).await;
        if let Some(field) = named {
            let (uri, doc) = write(field);
            let r = call(&c, "PUT", &uri, &doc, Some("agw")).await;
            assert!(refused(&r) && r.1.to_json().contains(*field), "{what}: [{field}] is named now: {} {}", r.0, r.1.to_json());
        }
        if let Some(field) = freed {
            let (uri, doc) = write(field);
            let r = call(&c, "PUT", &uri, &doc, Some("agw")).await;
            assert_eq!(r.0, 201, "{what}: [{field}] is named by nothing now: {}", r.1.to_json());
        }
    }
}

/// A request's changes are its callers' in whatever task makes them: work a request hands to
/// a task of its own goes through `rest::spawn_charged`, which carries the chain. A bare
/// spawn is the cluster's own work (a job's loop, a node's maintenance), so each file that
/// has one is listed here with what it spawns; a new one is looked at before it is added.
#[test]
fn work_a_request_hands_to_another_task_carries_its_callers() {
    // File (under src/) and what its bare spawns are.
    const OWN_WORK: &[(&str, &str)] = &[
        ("thread_pool.rs", "tests of the pool"),
        ("stack.rs", "a thread with a deeper stack, joined before the caller goes on"),
        ("engine/refresh.rs", "the refresh loop"),
        ("engine/mod.rs", "a test"),
        ("xpack/esql/ccs.rs", "a remote read"),
        ("xpack/ccr.rs", "a message to the leader cluster"),
        ("xpack/entsearch/sync/mod.rs", "a connector's sync job, which runs as its owner (internal::as_principal)"),
        ("xpack/entsearch/sync/postgres.rs", "a connection's driver"),
        ("xpack/entsearch/sync/roll_postgres.rs", "ending a sync's database login as the sync ends (roll Postgres' own SQL; nothing of the cluster read or changed)"),
        ("xpack/entsearch/sync/crawler/probe.rs", "parsing, off the reactor"),
        ("xpack/entsearch/sync/crawler/mod.rs", "parsing, off the reactor"),
        ("opensearch/alerting/tests.rs", "a test"),
        ("opensearch/alerting/mod.rs", "a monitor's run, which runs as its creator (internal::as_principal)"),
        ("remote/links.rs", "a call to another cluster"),
        ("remote/contexts.rs", "freeing a remote search context"),
        ("rest/mod.rs", "spawn_charged itself, and a request moved off the reactor whole"),
        ("xpack/security/mapping.rs", "compiling role mappings on a deeper stack, joined"),
        ("xpack/security/patterns.rs", "its tests: a small stack and racing askers"),
        ("xpack/security/named.rs", "freeing the restriction sources read before, off the check's path: no state read or changed"),
        ("notify/testing.rs", "a test server"),
        ("xpack/async_results.rs", "a test"),
        ("api/snapshots/elastic.rs", "reading files, off the reactor"),
        ("api/snapshots/elastic_restore.rs", "reading files, and restores the cluster resumes after a restart"),
        ("xpack/watcher/notify.rs", "sending a notification"),
        ("xpack/watcher/mod.rs", "a watch's run, which runs as its owner (internal::as_principal)"),
        ("otlp/mod.rs", "decoding, off the reactor"),
        ("opensearch/srw.rs", "ratings, off the reactor, and experiments failed after a restart"),
        ("opensearch/jobs.rs", "the jobs' loop"),
    ];
    let spawns = ["tokio::spawn(", "spawn_blocking(", "thread::spawn(", "thread::Builder::new()", "thread::scope(", "rayon::", "spawn_local(", "JoinSet", "handle.spawn(", "tokio::task::spawn(", "Runtime::spawn(", ".spawn(async"];
    let mut found: Vec<String> = sources().into_iter().filter(|(_, text)| spawns.iter().any(|s| text.contains(s))).map(|(p, _)| p.split("/src/").last().unwrap_or_default().to_string()).collect();
    found.sort();
    let mut listed: Vec<String> = OWN_WORK.iter().map(|(f, _)| f.to_string()).collect();
    listed.sort();
    assert_eq!(found, listed, "a file spawns work and isn't listed (or is listed and doesn't): say what the work is, and hand a request's own to rest::spawn_charged");
    let rest = sources().into_iter().find(|(p, _)| p.ends_with("src/rest/mod.rs")).unwrap().1;
    assert!(rest.contains("invariant::carried(fut)"), "spawn_charged carries the request's callers");
    assert!(rest.contains("invariant::in_request(&ctx,"), "a request's dispatch runs with its caller in the chain");
    let internal = sources().into_iter().find(|(p, _)| p.ends_with("src/xpack/internal.rs")).unwrap().1;
    assert!(internal.contains("invariant::as_owner(&p, f)"), "a job runs with its owner in the chain");
}
