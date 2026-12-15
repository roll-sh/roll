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
    set_up(&c, &[("PUT", "/inv-roll-000001", &format!(r#"{{"aliases":{{"inv-roll":{{"is_write_index":true}}}},"mappings":{MAPPINGS}}}"#))]).await;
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
        ("xpack/entsearch/sync/crawler/probe.rs", "parsing, off the reactor"),
        ("xpack/entsearch/sync/crawler/mod.rs", "parsing, off the reactor"),
        ("opensearch/alerting/tests.rs", "a test"),
        ("opensearch/alerting/mod.rs", "a monitor's run, which runs as its creator (internal::as_principal)"),
        ("remote/links.rs", "a call to another cluster"),
        ("remote/contexts.rs", "freeing a remote search context"),
        ("rest/mod.rs", "spawn_charged itself, and a request moved off the reactor whole"),
        ("xpack/security/mapping.rs", "compiling role mappings on a deeper stack, joined"),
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
    let spawns = ["tokio::spawn(", "spawn_blocking(", "thread::spawn(", "thread::Builder::new()", "thread::scope(", "rayon::", "spawn_local(", "JoinSet"];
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
