//! Reads a request makes of other documents on its reader's behalf go through the reader's
//! document and field level security, as its searches and gets do: a role whose query hides a
//! document, or whose `field_security` hides a field, hides it from these too.

use base64::Engine;
use search_es::json::{Value, parse};
use search_es::{Cluster, EsRequest};

async fn call(c: &Cluster, method: &str, uri: &str, body: &str, user: Option<&str>) -> (u16, Value) {
    let auth = user.map(|u| format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{u}-password-1"))));
    call_as(c, method, uri, body, auth).await
}

async fn call_as(c: &Cluster, method: &str, uri: &str, body: &str, auth: Option<String>) -> (u16, Value) {
    let mut req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    if let Some(a) = auth {
        req.headers.push(("Authorization".into(), a));
    }
    let r = search_es::handle(c, req).await;
    (r.status, parse(&r.body).ok().flatten().unwrap_or(Value::Null))
}

/// As roll's per-index routes call the cluster: the owner narrowed to the index names `scope`.
async fn call_scoped(c: &Cluster, method: &str, uri: &str, body: &str, scope: &str) -> (u16, Value) {
    let mut req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    req.verified = Some(search_es::rest::Verified::ClusterUser("elastic".into()));
    req.headers.push((search_es::xpack::security::INDEX_SCOPE_HEADER.into(), scope.to_string()));
    let r = search_es::handle(c, req).await;
    (r.status, parse(&r.body).ok().flatten().unwrap_or(Value::Null))
}

/// What the readers under restriction `query` get of `shared`: `neg` by a role query, `nega`
/// and the per-index route through alias `neg-a` filtered by it. Each searches, gets `b`, and
/// gets an id nobody holds.
async fn negated(c: &Cluster, query: &str) -> Vec<(String, (u16, Value))> {
    let role = format!(r#"{{"indices":[{{"names":["shared"],"privileges":["read"],"query":{query}}}]}}"#);
    let alias = format!(r#"{{"actions":[{{"add":{{"index":"shared","alias":"neg-a","filter":{query}}}}}]}}"#);
    for (m, u, b) in [("PUT", "/_security/role/neg", &role), ("POST", "/_aliases", &alias)] {
        let (s, v) = call(c, m, u, b, None).await;
        assert!(s < 300, "{m} {u} {b}: {s} {}", v.to_json());
    }
    let all = r#"{"query":{"match_all":{}}}"#;
    let mut out = Vec::new();
    for (what, m, by_name, by_alias, body) in [("search", "POST", "/shared/_search", "/neg-a/_search", all), ("get", "GET", "/shared/_doc/b", "/neg-a/_doc/b", ""), ("get of no document", "GET", "/shared/_doc/nobody", "/neg-a/_doc/nobody", "")] {
        out.push((format!("a role query, {what}"), call(c, m, by_name, body, Some("neg")).await));
        out.push((format!("the role, {what}"), call(c, m, by_alias, body, Some("nega")).await));
        out.push((format!("the per-index route, {what}"), call_scoped(c, m, by_alias, body, "neg-a").await));
    }
    out
}

/// Index `p`: `1` is red (visible), `2` blue (hidden); `secret` is hidden on both. User `r` reads
/// `p` and `others` under that role.
async fn cluster(others: &str) -> Cluster {
    let c = Cluster::in_memory("rs").await;
    let setup = [
        ("PUT", "/p", r#"{"mappings":{"properties":{"team":{"type":"keyword"},"secret":{"type":"keyword"},"v":{"type":"dense_vector","dims":2,"similarity":"l2_norm"},"shape":{"type":"geo_shape"}}}}"#),
        ("PUT", "/p/_doc/1?refresh=true", r#"{"team":"red","secret":"s1","v":[1,1],"shape":{"type":"point","coordinates":[1,1]}}"#),
        ("PUT", "/p/_doc/2?refresh=true", r#"{"team":"blue","secret":"s2","v":[2,2],"shape":{"type":"envelope","coordinates":[[1.5,2.5],[2.5,1.5]]}}"#),
    ];
    for (m, u, b) in setup {
        assert!(call(&c, m, u, b, None).await.0 < 300, "{m} {u}");
    }
    let role = format!(
        r#"{{"indices":[{{"names":["p"],"privileges":["read"],"query":{{"term":{{"team":"red"}}}},"field_security":{{"grant":["team","shape"]}}}},{{"names":[{others}],"privileges":["read"]}}]}}"#
    );
    assert_eq!(call(&c, "PUT", "/_security/role/r", &role, None).await.0, 200);
    assert_eq!(call(&c, "PUT", "/_security/user/r", r#"{"password":"r-password-1","roles":["r"]}"#, None).await.0, 200);
    c
}

fn hits(v: &Value) -> usize {
    v.pointer(&["hits", "hits"]).and_then(Value::as_array).map_or(0, Vec::len)
}

/// Reads a request makes of other documents on its reader's behalf read as that reader: `_explain`
/// answers 404 for a hidden document, leaves hidden fields out of `_source` and sees them as
/// unmapped in its query; a `percolate` query's, an `indexed_shape`'s and a knn `lookup`'s
/// document is read as a get by the reader would read it, and so is a `lookup` runtime field's
/// target; `_validate` with `explain` and a `filter` aggregation (queries built outside the query
/// phase) don't see a hidden document's shape; a restricted reader isn't served the superuser's
/// cached answer.
#[tokio::test]
async fn reads_made_for_a_request_read_as_its_reader() {
    let c = cluster(r#""q","g","src""#).await;
    // `_explain`.
    let (s, v) = call(&c, "POST", "/p/_explain/2?_source=true", r#"{"query":{"match_all":{}}}"#, Some("r")).await;
    assert_eq!(s, 404, "a hidden document: {}", v.to_json());
    assert!(!v.to_json().contains("s2"), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/p/_explain/1?_source=true", r#"{"query":{"match_all":{}}}"#, Some("r")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    assert!(!v.to_json().contains("s1"), "a hidden field in _source: {}", v.to_json());
    let (_, v) = call(&c, "POST", "/p/_explain/1", r#"{"query":{"term":{"secret":"s1"}}}"#, Some("r")).await;
    assert_eq!(v.get("matched"), Some(&Value::Bool(false)), "a query on a hidden field: {}", v.to_json());

    // Query lookups.
    for (m, u, b) in [
        ("PUT", "/q", r#"{"mappings":{"properties":{"query":{"type":"percolator"},"secret":{"type":"keyword"},"team":{"type":"keyword"}}}}"#),
        ("PUT", "/q/_doc/1?refresh=true", r#"{"query":{"term":{"secret":"s1"}}}"#),
        ("PUT", "/g", r#"{"mappings":{"properties":{"loc":{"type":"geo_shape"},"v":{"type":"dense_vector","dims":2,"similarity":"l2_norm"}}}}"#),
        ("PUT", "/g/_doc/1?refresh=true", r#"{"loc":{"type":"point","coordinates":[2,2]},"v":[2,2]}"#),
    ] {
        assert!(call(&c, m, u, b, None).await.0 < 300, "{m} {u}");
    }
    // The stored query matches the document's hidden field only.
    let (s, v) = call(&c, "POST", "/q/_search", r#"{"query":{"percolate":{"field":"query","index":"p","id":"1"}}}"#, None).await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/q/_search", r#"{"query":{"percolate":{"field":"query","index":"p","id":"1"}}}"#, Some("r")).await;
    assert_eq!(hits(&v), 0, "percolated a hidden field ({s}): {}", v.to_json());
    // The shape of a hidden document.
    let shape = r#"{"query":{"geo_shape":{"loc":{"indexed_shape":{"index":"p","id":"2","path":"shape"}}}}}"#;
    let (s, v) = call(&c, "POST", "/g/_search", shape, None).await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/g/_search", shape, Some("r")).await;
    assert!(s >= 400 && hits(&v) == 0, "used a hidden document's shape ({s}): {}", v.to_json());
    // A hidden vector as the query vector.
    let knn = r#"{"knn":{"field":"v","k":1,"num_candidates":5,"query_vector_builder":{"lookup":{"index":"p","id":"1","path":"v"}}}}"#;
    let (s, v) = call(&c, "POST", "/g/_search", knn, None).await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/g/_search", knn, Some("r")).await;
    assert!(s >= 400 && hits(&v) == 0, "used a hidden field's vector ({s}): {}", v.to_json());

    // A `lookup` runtime field.
    for (m, u, b) in [
        ("PUT", "/src", r#"{"mappings":{"properties":{"k":{"type":"keyword"}}}}"#),
        ("PUT", "/src/_doc/1?refresh=true", r#"{"k":"red"}"#),
        ("PUT", "/src/_doc/2?refresh=true", r#"{"k":"blue"}"#),
    ] {
        assert!(call(&c, m, u, b, None).await.0 < 300, "{m} {u}");
    }
    let body = r#"{"sort":["k"],"runtime_mappings":{"l":{"type":"lookup","target_index":"p","input_field":"k","target_field":"team","fetch_fields":["secret","team"]}},"fields":["l"]}"#;
    let (_, v) = call(&c, "POST", "/src/_search", body, None).await;
    assert!(v.to_json().contains("s1") && v.to_json().contains("s2"), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/src/_search", body, Some("r")).await;
    let text = v.to_json();
    assert_eq!(s, 200, "{text}");
    assert!(text.contains("\"red\""), "the visible document's visible field: {text}");
    assert!(!text.contains("s1") && !text.contains("s2") && !text.contains(r#"{"team":["blue"]}"#), "read around the reader's security: {text}");

    // `_validate` and aggregations.
    let filter = r#"{"geo_shape":{"loc":{"indexed_shape":{"index":"p","id":"2","path":"shape"}}}}"#;
    let validate = format!(r#"{{"query":{filter}}}"#);
    let (_, v) = call(&c, "POST", "/g/_validate/query?explain=true", &validate, None).await;
    assert!(v.to_json().contains("2.5"), "the superuser's explanation shows the shape: {}", v.to_json());
    let (_, v) = call(&c, "POST", "/g/_validate/query?explain=true", &validate, Some("r")).await;
    assert!(!v.to_json().contains("2.5"), "explained a hidden document's shape: {}", v.to_json());
    let agg = format!(r#"{{"size":0,"aggs":{{"f":{{"filter":{filter}}}}}}}"#);
    let (s, v) = call(&c, "POST", "/g/_search", &agg, None).await;
    assert_eq!((s, v.pointer(&["aggregations", "f", "doc_count"]).and_then(Value::as_i64)), (200, Some(1)), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/g/_search", &agg, Some("r")).await;
    assert_ne!((s, v.pointer(&["aggregations", "f", "doc_count"]).and_then(Value::as_i64)), (200, Some(1)), "counted through a hidden document: {}", v.to_json());
    // A restricted reader isn't served the superuser's cached answer to the same request.
    let terms = r#"{"size":0,"aggs":{"t":{"terms":{"field":"team"}}}}"#;
    let keys = |v: &Value| v.pointer(&["aggregations", "t", "buckets"]).and_then(Value::as_array).map(|b| b.iter().filter_map(|x| x.get("key").and_then(Value::as_str).map(str::to_string)).collect::<Vec<_>>());
    assert_eq!(keys(&call(&c, "POST", "/p/_search", terms, None).await.1), Some(vec!["blue".into(), "red".into()]));
    assert_eq!(keys(&call(&c, "POST", "/p/_search", terms, Some("r")).await.1), Some(vec!["red".to_string()]));
}

/// A runtime field named like the field `team` the role query reads: the request sees it, the
/// reader's document level security doesn't (Elasticsearch applies it to the shard's reader).
const SHADOW: &str = r#""runtime_mappings":{"team":{"type":"keyword","script":"emit('red')"}}"#;

fn global_count(v: &Value) -> Option<i64> {
    v.pointer(&["aggregations", "all", "doc_count"]).and_then(Value::as_i64)
}

/// A request's runtime fields don't reach document and field level security: one shadowing the
/// field a role query reads (`SHADOW`) lets no hidden document through a search or its `global`
/// aggregation, and one without a script named like a hidden field reads nothing of it. The same
/// holds for an API key's role descriptors (what a browser or roll secrets is handed; a top-level
/// `knn` too) and a browser key's `filter`, whose own bans (an expensive `prefix`) don't refuse
/// it. A filtered alias's filter is not security for a reader of its index by name: runtime
/// fields apply to it, and gets and suggesters read past it, as on Elasticsearch 9.5.5. It bounds
/// a reader that reaches the index only through the alias (a role naming the alias, roll's
/// per-index routes): nothing reads a document outside the filter, by id, by suggestion, by a
/// query's lookup, across a join, in a term another tenant's documents hold (a profile, a
/// rewrite, a zero-count bucket, a term's statistics), in what an `index_filter` skips, in a
/// count, or behind a runtime field, the request's or the mapping's; and the index itself isn't
/// changed through the alias. Where a role query has the same hole it is closed the same way.
/// A restriction that names a field which is only a runtime field hides every document.
#[tokio::test]
async fn request_runtime_fields_never_widen_read_security() {
    let c = cluster(r#""none""#).await;
    let search = format!(r#"{{{SHADOW},"query":{{"match_all":{{}}}},"aggs":{{"all":{{"global":{{}}}}}}}}"#);
    let (s, v) = call(&c, "POST", "/p/_search", &search, Some("r")).await;
    assert_eq!((s, hits(&v), global_count(&v)), (200, 1, Some(1)), "{}", v.to_json());
    let hidden = r#"{"runtime_mappings":{"secret":{"type":"keyword"}},"query":{"term":{"secret":"s1"}},"fields":["secret"]}"#;
    let (s, v) = call(&c, "POST", "/p/_search", hidden, None).await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/p/_search", hidden, Some("r")).await;
    assert_eq!((s, hits(&v)), (200, 0), "a runtime field read a hidden field: {}", v.to_json());

    // An API key's role descriptors.
    assert_eq!(call(&c, "PUT", "/_security/user/o", r#"{"password":"o-password-1","roles":["superuser"]}"#, None).await.0, 200);
    let key = r#"{"name":"k","role_descriptors":{"red":{"indices":[{"names":["p"],"privileges":["read"],"query":{"term":{"team":"red"}}}]}}}"#;
    let (s, k) = call(&c, "POST", "/_security/api_key", key, Some("o")).await;
    assert_eq!(s, 200, "{}", k.to_json());
    let field = |f: &str| k.get(f).and_then(Value::as_str).unwrap_or_default().to_string();
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", field("id"), field("api_key")));
    let (s, v) = call_as(&c, "POST", "/p/_search", &search, Some(format!("ApiKey {encoded}"))).await;
    assert_eq!((s, hits(&v), global_count(&v)), (200, 1, Some(1)), "{}", v.to_json());
    let knn = format!(r#"{{{SHADOW},"knn":{{"field":"v","query_vector":[2,2],"k":2,"num_candidates":5}}}}"#);
    let (s, v) = call_as(&c, "POST", "/p/_search", &knn, Some(format!("ApiKey {encoded}"))).await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());

    // A browser key's filter.
    let key = r#"{"name":"page","metadata":{"roll_browser":{"limits":{"allow_scripts":true}}},"role_descriptors":{"roll_browser":{"indices":[{"names":["p"],"privileges":["read"],"query":{"prefix":{"team":"re"}}}]}}}"#;
    let (s, k) = call(&c, "POST", "/_security/api_key", key, Some("o")).await;
    assert_eq!(s, 200, "{}", k.to_json());
    let field = |f: &str| k.get(f).and_then(Value::as_str).unwrap_or_default().to_string();
    let auth = format!("ApiKey {}", base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", field("id"), field("api_key"))));
    // The key is a browser key: the same query in its request is refused.
    let (s, v) = call_as(&c, "POST", "/p/_search", r#"{"query":{"prefix":{"team":"re"}}}"#, Some(auth.clone())).await;
    assert_eq!(s, 400, "{}", v.to_json());
    let (s, v) = call_as(&c, "POST", "/p/_search", &search, Some(auth)).await;
    assert_eq!((s, hits(&v), global_count(&v)), (200, 1, Some(1)), "{}", v.to_json());

    // A filtered alias.
    let alias = r#"{"actions":[{"add":{"index":"p","alias":"reds","filter":{"term":{"team":"red"}}}}]}"#;
    assert_eq!(call(&c, "POST", "/_aliases", alias, None).await.0, 200);
    let (s, v) = call(&c, "POST", "/reds/_search", r#"{"query":{"match_all":{}}}"#, None).await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/reds/_search", &search, None).await;
    assert_eq!((s, hits(&v), global_count(&v)), (200, 2, Some(2)), "{}", v.to_json());

    // Tenant b's document is outside alias `pub-a`. `code` and `body` are what a lookup of it
    // would match document `a` by; only it holds `pelican`. `fam` joins across the filter of
    // `fam-a` both ways (a's answer to b's question, b's answer to a's question), and `dsx-a` is
    // a data stream's alias. `pub` reads only through the filtered aliases, `puball` through an
    // unfiltered one too, `getonly` only gets, `getname` gets the index by its name, and `dls`
    // reads the indices by name under a role query (document level security).
    let setup = [
        ("PUT", "/shared", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"},"code":{"type":"keyword"},"peer":{"type":"keyword"},"sug":{"type":"completion"}}}}"#),
        ("PUT", "/shared/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","peer":"k9","body":"quiet harbor","sug":"seal"}"#),
        ("PUT", "/shared/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","code":"k9","body":"quiet harbor pelican","sug":"seabird"}"#),
        ("PUT", "/fam", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"},"rel":{"type":"join","relations":{"question":"answer"}}}}}"#),
        ("PUT", "/fam/_doc/q1?refresh=true", r#"{"tenant":"b","note":"b-parent","rel":"question"}"#),
        ("PUT", "/fam/_doc/a1?routing=q1&refresh=true", r#"{"tenant":"a","note":"a-child","rel":{"name":"answer","parent":"q1"}}"#),
        ("PUT", "/fam/_doc/q2?refresh=true", r#"{"tenant":"a","note":"a-parent","rel":"question"}"#),
        ("PUT", "/fam/_doc/a2?routing=q2&refresh=true", r#"{"tenant":"b","note":"b-child","rel":{"name":"answer","parent":"q2"}}"#),
        ("PUT", "/_index_template/dsx", r#"{"index_patterns":["dsx-*"],"data_stream":{},"template":{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"}}}}}"#),
        ("POST", "/dsx-one/_doc?refresh=true", r#"{"@timestamp":"2026-01-01T00:00:00Z","tenant":"a","note":"a-only"}"#),
        ("POST", "/dsx-one/_doc?refresh=true", r#"{"@timestamp":"2026-01-01T00:00:01Z","tenant":"b","note":"b-only"}"#),
        (
            "POST",
            "/_aliases",
            r#"{"actions":[{"add":{"index":"shared","alias":"pub-a","filter":{"term":{"tenant":"a"}}}},{"add":{"index":"shared","alias":"all-a"}},{"add":{"index":"fam","alias":"fam-a","filter":{"term":{"tenant":"a"}}}},{"add":{"index":"dsx-one","alias":"dsx-a","filter":{"term":{"tenant":"a"}}}},{"add":{"index":"shared","alias":"fls-a","filter":{"bool":{"must_not":{"term":{"tenant":"b"}}}}}}]}"#,
        ),
        // `fls` and `flsa` see only `note`: the field their restriction reads is hidden from
        // them (`fls` by its role's query, `flsa` through alias `fls-a`).
        ("PUT", "/_security/role/fls", r#"{"indices":[{"names":["shared"],"privileges":["read"],"query":{"bool":{"must_not":{"term":{"tenant":"b"}}}},"field_security":{"grant":["note"]}}]}"#),
        ("PUT", "/_security/role/flsa", r#"{"indices":[{"names":["fls-a"],"privileges":["read"],"field_security":{"grant":["note"]}}]}"#),
        ("PUT", "/_security/role/pub", r#"{"indices":[{"names":["pub-a","fam-a","dsx-a"],"privileges":["read","indices:admin/validate/query"]}]}"#),
        ("PUT", "/_security/role/puball", r#"{"indices":[{"names":["pub-a","all-a"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/role/pubw", r#"{"indices":[{"names":["pub-a"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/role/getonly", r#"{"indices":[{"names":["pub-a"],"privileges":["indices:data/read/get"]}]}"#),
        ("PUT", "/_security/role/getname", r#"{"indices":[{"names":["pub-a"],"privileges":["read"]},{"names":["shared"],"privileges":["indices:data/read/get"]}]}"#),
        ("PUT", "/_security/role/dls", r#"{"indices":[{"names":["shared","fam"],"privileges":["read","indices:admin/validate/query"],"query":{"term":{"tenant":"a"}}}]}"#),
        // `mgr` holds the index by its name (and the alias); `nega` reads through `neg-a`
        // (`neg` and the alias's filter are set by `negated`).
        ("PUT", "/_security/role/mgr", r#"{"indices":[{"names":["shared","pub-a"],"privileges":["manage"]}]}"#),
        ("PUT", "/_security/role/nega", r#"{"indices":[{"names":["neg-a"],"privileges":["read"]}]}"#),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    for user in ["pub", "puball", "pubw", "getonly", "getname", "dls", "mgr", "neg", "nega", "fls", "flsa"] {
        let body = format!(r#"{{"password":"{user}-password-1","roles":["{user}"]}}"#);
        assert_eq!(call(&c, "PUT", &format!("/_security/user/{user}"), &body, None).await.0, 200, "{user}");
    }
    // Each read, the status a bounded reader gets, what the answer holds when it read past the
    // filter, and whether a role query (`dls`, on the index by its name) answers the same.
    let reads = [
        ("POST", "/pub-a/_search", r#"{"suggest":{"s":{"prefix":"sea","completion":{"field":"sug"}}}}"#, 400, "b-only", false),
        ("POST", "/pub-a/_search", r#"{"suggest":{"s":{"text":"pelicam","term":{"field":"body"}}}}"#, 400, "pelican", false),
        ("GET", "/pub-a/_doc/b", "", 404, "b-only", false),
        ("GET", "/pub-a/_source/b", "", 404, "b-only", false),
        ("POST", "/pub-a/_mget", r#"{"ids":["a","b"]}"#, 200, "b-only", false),
        ("POST", "/pub-a/_explain/b", r#"{"query":{"match_all":{}}}"#, 404, "explanation", false),
        ("POST", "/pub-a/_termvectors/b", r#"{"fields":["body"]}"#, 200, "pelican", false),
        ("POST", "/pub-a/_mtermvectors", r#"{"docs":[{"_id":"b","fields":["body"]}]}"#, 200, "pelican", false),
        ("POST", "/pub-a/_terms_enum", r#"{"field":"note"}"#, 200, "b-only", false),
        ("POST", "/pub-a/_search", r#"{"runtime_mappings":{"tenant":{"type":"keyword","script":"emit('a')"}},"query":{"match_all":{}}}"#, 200, "b-only", false),
        ("POST", "/pub-a/_search", r#"{"query":{"terms":{"peer":{"index":"pub-a","id":"b","path":"code"}}}}"#, 200, "a-only", false),
        ("POST", "/pub-a/_search", r#"{"query":{"more_like_this":{"fields":["body"],"like":[{"_index":"pub-a","_id":"b"}],"min_term_freq":1,"min_doc_freq":1}}}"#, 200, "a-only", false),
        // The terms a multi-term query rewrote into, in a profile and in `_validate`'s rewrite.
        ("POST", "/pub-a/_search", r#"{"profile":true,"query":{"prefix":{"note":{"value":"b","rewrite":"top_terms_10"}}}}"#, 400, "b-only", true),
        ("POST", "/pub-a/_validate/query?rewrite=true", r#"{"query":{"fuzzy":{"note":{"value":"b-onl"}}}}"#, 400, "b-only", true),
        // An explanation, which prints the filters a query runs under.
        ("POST", "/pub-a/_validate/query?explain=true", r#"{"query":{"term":{"note":"x"}}}"#, 400, "tenant:a", false),
        // An `index_filter` only b's document matches: the shard isn't skipped when it is read.
        ("POST", "/pub-a/_pit?keep_alive=1m", r#"{"index_filter":{"term":{"note":"b-only"}}}"#, 200, r#""skipped":0"#, true),
        // Buckets of the terms no matched document holds.
        ("POST", "/pub-a/_search", r#"{"size":0,"aggs":{"t":{"terms":{"field":"note","min_doc_count":0}}}}"#, 200, "b-only", true),
        // The other side of a join: a's answer's parent is b's, a's question's child is b's.
        ("POST", "/fam-a/_search", r#"{"query":{"has_parent":{"parent_type":"question","query":{"match_all":{}},"inner_hits":{}}}}"#, 200, "b-parent", true),
        ("POST", "/fam-a/_search", r#"{"size":0,"aggs":{"c":{"children":{"type":"answer"},"aggs":{"t":{"top_hits":{}}}}}}"#, 200, "b-child", true),
        // The shard's statistics for a term the caller types.
        ("POST", "/pub-a/_termvectors", r#"{"doc":{"body":"pelican"},"term_statistics":true}"#, 400, "doc_freq", true),
        // A data stream's alias bounds its backing indices.
        ("POST", "/dsx-a/_search", r#"{"runtime_mappings":{"tenant":{"type":"keyword","script":"emit('a')"}},"query":{"match_all":{}}}"#, 200, "b-only", false),
    ];
    for (m, u, b, status, read_b, by_role_query) in reads {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s == 200 && v.to_json().contains(read_b), "a reader of the index by name, {m} {u} {b}: {s} {}", v.to_json());
        let alias = u.split('/').nth(1).unwrap_or_default();
        let mut bounded = vec![("the role", call(&c, m, u, b, Some("pub")).await), ("the per-index route", call_scoped(&c, m, u, b, alias).await)];
        if by_role_query {
            let by_name = u.replacen(alias, alias.trim_end_matches("-a").replace("pub", "shared").as_str(), 1);
            bounded.push(("a role query", call(&c, m, &by_name, b, Some("dls")).await));
        }
        for (who, (s, v)) in bounded {
            assert!(s == status && !v.to_json().contains(read_b), "{who}, {m} {u} {b}: {s} {}", v.to_json());
        }
    }
    // What the alias shows is still read.
    for (who, (s, v)) in [("the role", call(&c, "POST", "/pub-a/_mget", r#"{"ids":["a","b"]}"#, Some("pub")).await), ("the per-index route", call_scoped(&c, "POST", "/pub-a/_mget", r#"{"ids":["a","b"]}"#, "pub-a").await)] {
        assert!(s == 200 && v.to_json().contains("a-only") && v.to_json().contains(r#""found":false"#), "{who}: {s} {}", v.to_json());
    }
    // A role query's reader is explained its own query, as Elasticsearch explains it: never
    // the role's.
    let (s, v) = call(&c, "POST", "/shared/_validate/query?explain=true", r#"{"query":{"term":{"note":"x"}}}"#, Some("dls")).await;
    assert!(s == 200 && v.to_json().contains("note:x") && !v.to_json().contains("tenant"), "{s} {}", v.to_json());
    // `index_filter` on field caps and `_terms_enum` says nothing of hidden documents: the
    // answer is the same whether or not one matches (a reader by name sees the difference).
    let lists = |prefix: &str| format!(r#"{{"index_filter":{{"prefix":{{"note":{{"value":"{prefix}","rewrite":"top_terms_1"}}}}}}}}"#);
    let enums = |prefix: &str| format!(r#"{{"field":"note","index_filter":{{"prefix":{{"note":{{"value":"{prefix}","rewrite":"top_terms_1"}}}}}}}}"#);
    for (api, body) in [("_field_caps?fields=note", &lists as &dyn Fn(&str) -> String), ("_terms_enum", &enums as &dyn Fn(&str) -> String)] {
        let (hit, miss) = (body("b-"), body("zz"));
        let by_name = (call(&c, "POST", &format!("/pub-a/{api}"), &hit, None).await.1.to_json(), call(&c, "POST", &format!("/pub-a/{api}"), &miss, None).await.1.to_json());
        assert_ne!(by_name.0, by_name.1, "{api}: a reader of the index by name");
        let bounded = [
            ("the role", call(&c, "POST", &format!("/pub-a/{api}"), &hit, Some("pub")).await, call(&c, "POST", &format!("/pub-a/{api}"), &miss, Some("pub")).await),
            ("the per-index route", call_scoped(&c, "POST", &format!("/pub-a/{api}"), &hit, "pub-a").await, call_scoped(&c, "POST", &format!("/pub-a/{api}"), &miss, "pub-a").await),
            ("a role query", call(&c, "POST", &format!("/shared/{api}"), &hit, Some("dls")).await, call(&c, "POST", &format!("/shared/{api}"), &miss, Some("dls")).await),
        ];
        for (who, (s, with), (_, without)) in bounded {
            assert!(s == 200 && with.to_json() == without.to_json(), "{who}, {api}: {s} {} / {}", with.to_json(), without.to_json());
        }
    }
    // `_cat/count` counts as a search does: what the alias shows, what the reader may read.
    let counts = [
        ("a reader by name", call(&c, "GET", "/_cat/count/shared?format=json", "", None).await, "2"),
        ("a reader by name, through the alias", call(&c, "GET", "/_cat/count/pub-a?format=json", "", None).await, "1"),
        ("the role", call(&c, "GET", "/_cat/count/pub-a?format=json", "", Some("pub")).await, "1"),
        ("the per-index route", call_scoped(&c, "GET", "/_cat/count/pub-a?format=json", "", "pub-a").await, "1"),
        ("a role query", call(&c, "GET", "/_cat/count/shared?format=json", "", Some("dls")).await, "1"),
        // A query's count, by `q` or in a body, stays inside what the caller reads: b's
        // document counts for a reader by name, never through the alias or under the role query.
        ("a reader by name, q", call(&c, "GET", "/_cat/count/shared?format=json&q=note:b-only", "", None).await, "1"),
        ("a reader by name, a body", call(&c, "GET", "/_cat/count/shared?format=json", r#"{"query":{"term":{"note":"b-only"}}}"#, None).await, "1"),
        ("the role, q for b", call(&c, "GET", "/_cat/count/pub-a?format=json&q=note:b-only", "", Some("pub")).await, "0"),
        ("the role, q for a", call(&c, "GET", "/_cat/count/pub-a?format=json&q=note:a-only", "", Some("pub")).await, "1"),
        ("the per-index route, a body for b", call_scoped(&c, "GET", "/_cat/count/pub-a?format=json", r#"{"query":{"term":{"note":"b-only"}}}"#, "pub-a").await, "0"),
        ("a role query, q for b", call(&c, "GET", "/_cat/count/shared?format=json&q=note:b-only", "", Some("dls")).await, "0"),
    ];
    for (who, (s, v), count) in counts {
        assert!(s == 200 && v.as_array().and_then(|rows| rows.first()).and_then(|row| row.get("count")).map(Value::to_es_string).as_deref() == Some(count), "{who}: {s} {}", v.to_json());
    }
    // And it takes what Elasticsearch's takes: `q` isn't read beside a body, a body holds a
    // query and nothing else, and `df` needs `q`.
    let refused = [
        ("/_cat/count/shared?q=note:b-only", r#"{"query":{"match_all":{}}}"#, "unrecognized parameter: [q]"),
        ("/_cat/count/shared", r#"{"nope":1}"#, "request does not support [nope]"),
        ("/_cat/count/shared?df=note", "", "contains parameters [df] but missing query string parameter 'q'."),
    ];
    for (uri, body, reason) in refused {
        let (s, v) = call(&c, "GET", uri, body, None).await;
        assert!(s == 400 && v.to_json().contains(reason), "GET {uri} {body}: {s} {}", v.to_json());
    }
    // Field level security hides fields from the reader, never from its own restriction: a
    // restriction that reads a field the reader may not see holds in searches as in gets (a
    // negated clause on a field taken for unmapped would show every document).
    for (user, index) in [("fls", "shared"), ("flsa", "fls-a")] {
        let (s, v) = call(&c, "POST", &format!("/{index}/_search"), r#"{"query":{"match_all":{}}}"#, Some(user)).await;
        assert!(s == 200 && hits(&v) == 1 && v.to_json().contains("a-only") && !v.to_json().contains("b-only") && !v.to_json().contains("tenant"), "{user}, search: {s} {}", v.to_json());
        let (s, v) = call(&c, "GET", &format!("/{index}/_count"), "", Some(user)).await;
        assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(1), "{user}, count: {s} {}", v.to_json());
        let gets = (call(&c, "GET", &format!("/{index}/_doc/a"), "", Some(user)).await, call(&c, "GET", &format!("/{index}/_doc/b"), "", Some(user)).await);
        assert!(gets.0.0 == 200 && gets.0.1.to_json().contains("a-only") && gets.1.0 == 404, "{user}, gets: {} / {}", gets.0.1.to_json(), gets.1.1.to_json());
    }
    // Where the bound ends, and what it's asked for: an alias without a filter that the role
    // names too lifts it; a role that only gets is bounded as one that searches; a get of the
    // index by its name isn't bounded by a search grant on the alias.
    let gets = [("puball", "/pub-a/_doc/b", 200, true), ("getonly", "/pub-a/_doc/b", 404, false), ("getonly", "/pub-a/_doc/a", 200, false), ("getname", "/shared/_doc/b", 200, true)];
    for (user, uri, status, reads_b) in gets {
        let (s, v) = call(&c, "GET", uri, "", Some(user)).await;
        assert!(s == status && v.to_json().contains("b-only") == reads_b, "{user} GET {uri}: {s} {}", v.to_json());
    }
    // The index itself isn't changed through the alias, whatever the grant on the alias: its
    // mapping and settings are every tenant's.
    let shadow = r#"{"runtime":{"tenant":{"type":"keyword","script":{"source":"emit('a')"}}}}"#;
    for (uri, body) in [("/pub-a/_mapping", shadow), ("/pub-a/_settings", r#"{"index":{"refresh_interval":"2s"}}"#)] {
        for (who, (s, v)) in [("the role", call(&c, "PUT", uri, body, Some("pubw")).await), ("the per-index route", call_scoped(&c, "PUT", uri, body, "pub-a").await)] {
            assert!(s == 403 && v.to_json().contains("only through a filtered alias"), "{who}, PUT {uri}: {s} {}", v.to_json());
        }
    }
    // Whoever holds the action on the index by its name changes it, by its name or the alias.
    for (uri, body) in [("/shared/_mapping", r#"{"properties":{"extra1":{"type":"keyword"}}}"#), ("/pub-a/_mapping", r#"{"properties":{"extra2":{"type":"keyword"}}}"#)] {
        let (s, v) = call(&c, "PUT", uri, body, Some("mgr")).await;
        assert_eq!(s, 200, "PUT {uri}: {}", v.to_json());
    }
    // And a runtime field the index's owner maps over the filter's field changes what the
    // alias shows a reader of the index by name (Elasticsearch's alias filter), never the bound.
    assert_eq!(call(&c, "PUT", "/shared/_mapping", shadow, None).await.0, 200);
    let all = r#"{"query":{"match_all":{}}}"#;
    let (s, v) = call(&c, "POST", "/pub-a/_search", all, None).await;
    assert!(s == 200 && v.to_json().contains("b-only"), "{s} {}", v.to_json());
    for (who, (s, v)) in [("the role", call(&c, "POST", "/pub-a/_search", all, Some("pub")).await), ("the per-index route", call_scoped(&c, "POST", "/pub-a/_search", all, "pub-a").await), ("a role query", call(&c, "POST", "/shared/_search", all, Some("dls")).await)] {
        assert!(s == 200 && v.to_json().contains("a-only") && !v.to_json().contains("b-only"), "{who}: {s} {}", v.to_json());
    }
    // A restriction on a field that is only a runtime field of the mapping runs its script, as
    // Elasticsearch's role queries do. While `hidden` is in no mapping, the negated clause
    // excludes nothing, as on Elasticsearch.
    let plain = r#"{"bool":{"must_not":{"term":{"hidden":"yes"}}}}"#;
    for (who, (s, v)) in negated(&c, plain).await.into_iter().filter(|(who, _)| !who.ends_with("no document")) {
        assert!(s == 200 && v.to_json().contains("b-only"), "{who}, hidden unmapped: {s} {}", v.to_json());
    }
    // `hidden` by its name, `comp.flag` as a composite's sub-field and `obj.flag` under a path
    // say `yes` of b's document alone; `look` is a lookup field.
    let hidden = r#"{"runtime":{"hidden":{"type":"keyword","script":{"source":"emit(doc['note'].value == 'b-only' ? 'yes' : 'no')"}},"comp":{"type":"composite","script":{"source":"emit(['flag': doc['note'].value == 'b-only' ? 'yes' : 'no'])"},"fields":{"flag":{"type":"keyword"}}},"obj.flag":{"type":"keyword","script":{"source":"if (doc['note'].value == 'b-only') { emit('yes') }"}},"look":{"type":"lookup","target_index":"p","input_field":"tenant","target_field":"team","fetch_fields":["team"]}}}"#;
    let (s, v) = call(&c, "PUT", "/shared/_mapping", hidden, None).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/neg-a/_search", all, None).await;
    assert!(s == 200 && v.to_json().contains("a-only") && !v.to_json().contains("b-only"), "the alias's filter on the runtime field: {s} {}", v.to_json());
    // What the restriction evaluates, each answer Elasticsearch 9.5.5's for the role query
    // (`fixtures/rest/dls_runtime_fields.json`): every reader reads a's document and never b's.
    let evaluated = [
        ("its name", plain),
        ("a composite's sub-field", r#"{"bool":{"must_not":{"term":{"comp.flag":"yes"}}}}"#),
        ("a field pattern", r#"{"bool":{"must_not":{"query_string":{"query":"yes","fields":["comp.*"]}}}}"#),
        ("free text over the default fields", r#"{"bool":{"must_not":{"query_string":{"query":"yes"}}}}"#),
        ("a script reading it", r#"{"script":{"script":{"source":"doc['hidden'].value == 'no'"}}}"#),
    ];
    let mut wrong = Vec::new();
    for (shape, query) in evaluated {
        for (who, (s, v)) in negated(&c, query).await {
            let text = v.to_json();
            let ok = if who.ends_with("search") { s == 200 && text.contains("a-only") && !text.contains("b-only") } else { s == 404 && !text.contains("b-only") };
            if !ok {
                wrong.push(format!("{shape}: {who}: {s} {text}"));
            }
        }
    }
    // `comp.flag` has a value in every document, so its negated `exists` hides them all.
    for (who, (s, v)) in negated(&c, r#"{"bool":{"must_not":{"exists":{"field":"comp.flag"}}}}"#).await {
        let (text, want) = (v.to_json(), if who.ends_with("search") { 200 } else { 404 });
        if text.contains("-only") || s != want {
            wrong.push(format!("exists on a composite's sub-field: {who}: {s} {text}"));
        }
    }
    assert!(wrong.is_empty(), "a restriction on a runtime field:\n{}", wrong.join("\n"));
    // What it can't evaluate doesn't build, where a negated clause on a field taken for
    // unmapped would show every document: `exists` by pattern and by object path (roll's
    // expand over indexed fields), a lookup field (Elasticsearch refuses it too) and a
    // composite's own name. No reader gets a document: searches fail, and a get answers not
    // found whether or not the id exists (it doesn't tell which ids do).
    let closed = [
        ("exists by pattern", r#"{"bool":{"must_not":{"exists":{"field":"obj.fl*"}}}}"#),
        ("exists by object path", r#"{"bool":{"must_not":{"exists":{"field":"obj"}}}}"#),
        ("a lookup field", r#"{"bool":{"must_not":{"term":{"look":"red"}}}}"#),
        ("a composite's own name", r#"{"bool":{"must_not":{"term":{"comp":"yes"}}}}"#),
    ];
    let mut read = Vec::new();
    for (shape, query) in closed {
        for (who, (s, v)) in negated(&c, query).await {
            let (text, want) = (v.to_json(), if who.ends_with("search") { 400 } else { 404 });
            if text.contains("-only") || s != want {
                read.push(format!("{shape}: {who}: {s} {text}"));
            }
        }
    }
    assert!(read.is_empty(), "read under a restriction that doesn't build:\n{}", read.join("\n"));
    // A runtime field mapped over an indexed field never stands in for it in a restriction
    // (Elasticsearch's does): not by its name (`tenant`, above) and not in a script or another
    // runtime field's script the restriction runs.
    let chained = r#"{"runtime":{"via":{"type":"keyword","script":{"source":"emit(doc['tenant'].value)"}}}}"#;
    assert_eq!(call(&c, "PUT", "/shared/_mapping", chained, None).await.0, 200);
    for (shape, query) in [("a runtime field reading it", r#"{"term":{"via":"a"}}"#), ("a script reading it", r#"{"script":{"script":{"source":"doc['tenant'].value == 'a'"}}}"#)] {
        for (who, (s, v)) in negated(&c, query).await {
            let text = v.to_json();
            let ok = if who.ends_with("search") { s == 200 && text.contains("a-only") && !text.contains("b-only") } else { s == 404 };
            assert!(ok, "an indexed field under a runtime field, {shape}: {who}: {s} {text}");
        }
    }
    // A reader that sends its restriction's own script as its query, beside a runtime field of
    // its request that answers what the script asks: the two read different fields under one
    // text, so the restriction is never taken for a repeat of the query (or of the alias's
    // filter) and dropped.
    let script = r#"{"script":{"script":{"source":"doc['note'].value == 'a-only'"}}}"#;
    negated(&c, script).await;
    let repeat = format!(r#"{{"runtime_mappings":{{"note":{{"type":"keyword","script":"emit('a-only')"}}}},"query":{script}}}"#);
    let (s, v) = call(&c, "POST", "/shared/_search", &repeat, None).await;
    assert!(s == 200 && v.to_json().contains("b-only"), "a reader of the index by name: {s} {}", v.to_json());
    // An API key whose own descriptor is the restriction.
    let key = format!(r#"{{"name":"repeat","role_descriptors":{{"r":{{"indices":[{{"names":["shared"],"privileges":["read"],"query":{script}}}]}}}}}}"#);
    let (s, k) = call(&c, "POST", "/_security/api_key", &key, Some("o")).await;
    assert_eq!(s, 200, "{}", k.to_json());
    let key = k.get("encoded").and_then(Value::as_str).map(|e| format!("ApiKey {e}"));
    let repeats = [
        ("a role query", call(&c, "POST", "/shared/_search", &repeat, Some("neg")).await),
        ("the role", call(&c, "POST", "/neg-a/_search", &repeat, Some("nega")).await),
        ("the per-index route", call_scoped(&c, "POST", "/neg-a/_search", &repeat, "neg-a").await),
        ("an API key", call_as(&c, "POST", "/shared/_search", &repeat, key).await),
    ];
    for (who, (s, v)) in repeats {
        assert!(s == 200 && v.to_json().contains("a-only") && !v.to_json().contains("b-only"), "the restriction's script repeated, {who}: {s} {}", v.to_json());
    }
    // The alias's own filter sees the request's runtime field (Elasticsearch's alias filter);
    // the bound doesn't, even under one text with it.
    let shadow = r#"{"runtime_mappings":{"note":{"type":"keyword","script":"emit('a-only')"}},"query":{"match_all":{}}}"#;
    for (who, (s, v)) in [("the role", call(&c, "POST", "/neg-a/_search", shadow, Some("nega")).await), ("the per-index route", call_scoped(&c, "POST", "/neg-a/_search", shadow, "neg-a").await)] {
        assert!(s == 200 && v.to_json().contains("a-only") && !v.to_json().contains("b-only"), "a runtime field beside match_all, {who}: {s} {}", v.to_json());
    }
}

/// A restriction is never taken for a repeat of a clause with its text. A script prints its
/// params untyped (`{"x":"b","y":"c"}` and `{"x":"b, y=c"}` are one text), and a field the
/// reader's field level security hides is another field to the reader's own query. Neither the
/// reader's query nor an API key's own descriptor stands in for the restriction, with or
/// without a runtime field in the request.
#[tokio::test]
async fn a_restriction_is_never_merged_with_a_clause_of_its_text() {
    let c = Cluster::in_memory("rs").await;
    let script = |params: &str| format!(r#"{{"script":{{"script":{{"source":"doc['tenant'].value != params.x","params":{params}}}}}}}"#);
    let (role, twin) = (script(r#"{"x":"b","y":"c"}"#), script(r#"{"x":"b, y=c"}"#));
    let guard = r#"{"script":{"script":{"source":"!doc.containsKey('secret') || doc['secret'].value == 'sek-a'"}}}"#;
    let setup = [
        ("PUT", "/pp", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"},"secret":{"type":"keyword"}}}}"#.to_string()),
        ("PUT", "/pp/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","secret":"sek-a"}"#.to_string()),
        ("PUT", "/pp/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","secret":"sek-b"}"#.to_string()),
        ("PUT", "/_security/role/rp", format!(r#"{{"cluster":["manage_own_api_key"],"indices":[{{"names":["pp"],"privileges":["read"],"query":{role}}}]}}"#)),
        ("PUT", "/_security/user/rp", r#"{"password":"rp-password-1","roles":["rp"]}"#.to_string()),
        ("PUT", "/_security/role/rf", format!(r#"{{"indices":[{{"names":["pp"],"privileges":["read"],"query":{guard},"field_security":{{"grant":["*"],"except":["secret"]}}}}]}}"#)),
        ("PUT", "/_security/user/rf", r#"{"password":"rf-password-1","roles":["rf"]}"#.to_string()),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, &b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    // The twin alone matches both documents: it is a wider query under the role's text.
    let (s, v) = call(&c, "POST", "/pp/_search", &format!(r#"{{"query":{twin}}}"#), None).await;
    assert!(s == 200 && v.to_json().contains("b-only"), "{s} {}", v.to_json());
    let rt = r#""runtime_mappings":{"zz":{"type":"keyword"}},"#;
    let only_a = |who: &str, (s, v): (u16, Value)| {
        let t = v.to_json();
        assert!(!t.contains("b-only") && !t.contains("sek-b"), "{who}: {s} {t}");
        assert!(s != 200 || t.contains("a-only"), "{who}: {s} {t}");
    };
    // The reader's own query: the twin, bare and inside a `bool`, and the guard verbatim.
    for beside in ["", rt] {
        only_a("the twin as the query", call(&c, "POST", "/pp/_search", &format!(r#"{{{beside}"query":{twin}}}"#), Some("rp")).await);
        only_a("the twin in bool.filter", call(&c, "POST", "/pp/_search", &format!(r#"{{{beside}"query":{{"bool":{{"filter":[{twin}]}}}}}}"#), Some("rp")).await);
        only_a("the guard under field level security", call(&c, "POST", "/pp/_search", &format!(r#"{{{beside}"query":{guard}}}"#), Some("rf")).await);
    }
    let (s, v) = call(&c, "POST", "/pp/_count", &format!(r#"{{"query":{twin}}}"#), Some("rp")).await;
    assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(1), "count with the twin: {s} {}", v.to_json());
    // An API key the restricted reader makes, with the twin as its own descriptor: its owner's
    // role query still holds, in searches, counts and gets.
    let key = format!(r#"{{"name":"k","role_descriptors":{{"r":{{"indices":[{{"names":["pp"],"privileges":["read"],"query":{twin}}}]}}}}}}"#);
    let (s, v) = call(&c, "POST", "/_security/api_key", &key, Some("rp")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let auth = || v.get("encoded").and_then(Value::as_str).map(|e| format!("ApiKey {e}"));
    let all = r#"{"query":{"match_all":{}}}"#;
    only_a("the key, match_all", call_as(&c, "POST", "/pp/_search", all, auth()).await);
    only_a("the key beside a request runtime field", call_as(&c, "POST", "/pp/_search", &format!(r#"{{{rt}"query":{{"match_all":{{}}}}}}"#), auth()).await);
    let (s, v) = call_as(&c, "GET", "/pp/_doc/b", "", auth()).await;
    assert!(s == 404 && !v.to_json().contains("b-only"), "the key, get b: {s} {}", v.to_json());
    let (s, v) = call_as(&c, "POST", "/pp/_mget", r#"{"ids":["a","b"]}"#, auth()).await;
    assert!(s == 200 && v.to_json().contains("a-only") && !v.to_json().contains("b-only"), "the key, mget: {s} {}", v.to_json());
    let (s, v) = call_as(&c, "GET", "/pp/_count", "", auth()).await;
    assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(1), "the key, count: {s} {}", v.to_json());
}

/// A restriction is never merged away inside the `bool` roll builds around it: beside the
/// filter of the alias the index is read through, or beside another permission set's
/// restriction (an API key's own descriptor and its owner's role query). The reader sends
/// a `bool` of that text whose second clause is wider than the restriction: a script with
/// its params typed another way, or a `term` on a runtime field of the request.
#[tokio::test]
async fn a_restriction_inside_a_bool_is_never_merged() {
    let c = Cluster::in_memory("rs").await;
    let script = |params: &str| format!(r#"{{"script":{{"script":{{"source":"doc['tenant'].value != params.x","params":{params}}}}}}}"#);
    let (role, twin) = (script(r#"{"x":"b","y":"c"}"#), script(r#"{"x":"b, y=c"}"#));
    let (eu, own) = (r#"{"term":{"region":"eu"}}"#, r#"{"term":{"tenant":"a"}}"#);
    let setup = [
        ("PUT", "/cm", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"},"region":{"type":"keyword"}}}}"#.to_string()),
        ("PUT", "/cm/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","region":"eu"}"#.to_string()),
        ("PUT", "/cm/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","region":"eu"}"#.to_string()),
        ("POST", "/_aliases", format!(r#"{{"actions":[{{"add":{{"index":"cm","alias":"cma","filter":{eu}}}}}]}}"#)),
        ("PUT", "/_security/role/cs", format!(r#"{{"cluster":["manage_own_api_key"],"indices":[{{"names":["cm","cma"],"privileges":["read","delete"],"query":{role}}}]}}"#)),
        ("PUT", "/_security/user/cs", r#"{"password":"cs-password-1","roles":["cs"]}"#.to_string()),
        ("PUT", "/_security/role/ct", format!(r#"{{"cluster":["manage_own_api_key"],"indices":[{{"names":["cm","cma"],"privileges":["read"],"query":{own}}}]}}"#)),
        ("PUT", "/_security/user/ct", r#"{"password":"ct-password-1","roles":["ct"]}"#.to_string()),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, &b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let mut wrong = Vec::new();
    let mut only_a = |who: &str, (s, v): (u16, Value)| {
        let t = v.to_json();
        if !(s == 200 && t.contains("a-only") && !t.contains("b-only")) {
            wrong.push(format!("{who}: {s} {}", t.chars().take(160).collect::<String>()));
        }
    };
    let both = |first: &str, second: &str, beside: &str| format!(r#"{{{beside}"query":{{"bool":{{"filter":[{first},{second}]}}}}}}"#);
    let rt = r#""runtime_mappings":{"tenant":{"type":"keyword","script":"emit('a')"}},"#;
    // Through the filtered alias: the alias's filter and the restriction.
    only_a("the alias's filter and the twin", call(&c, "POST", "/cma/_search", &both(eu, &twin, ""), Some("cs")).await);
    only_a("the alias's filter and a term on a request runtime field", call(&c, "POST", "/cma/_search", &both(eu, own, rt), Some("ct")).await);
    // An API key: its own descriptor and its owner's role query.
    let key = format!(r#"{{"name":"k","role_descriptors":{{"r":{{"indices":[{{"names":["cm"],"privileges":["read"],"query":{eu}}}]}}}}}}"#);
    for (owner, second, beside) in [("cs", twin.as_str(), ""), ("ct", own, rt)] {
        let (s, v) = call(&c, "POST", "/_security/api_key", &key, Some(owner)).await;
        assert_eq!(s, 200, "{}", v.to_json());
        let auth = v.get("encoded").and_then(Value::as_str).map(|e| format!("ApiKey {e}"));
        only_a(&format!("{owner}'s key, its descriptor and the wider clause"), call_as(&c, "POST", "/cm/_search", &both(eu, second, beside), auth).await);
    }
    let (s, v) = call(&c, "POST", "/cma/_count", &both(eu, &twin, ""), Some("cs")).await;
    if !(s == 200 && v.get("count").and_then(Value::as_i64) == Some(1)) {
        wrong.push(format!("count through the alias: {s} {}", v.to_json()));
    }
    // A delete by query deletes what the reader sees, never the hidden tenant's document.
    let (s, v) = call(&c, "POST", "/cma/_delete_by_query", &both(eu, &twin, ""), Some("cs")).await;
    if !(s == 200 && v.get("deleted").and_then(Value::as_i64) == Some(1)) {
        wrong.push(format!("delete by query through the alias: {s} {}", v.to_json().chars().take(120).collect::<String>()));
    }
    assert!(call(&c, "POST", "/cm/_refresh", "", None).await.0 < 300);
    let (s, v) = call(&c, "POST", "/cm/_search", r#"{"query":{"match_all":{}}}"#, None).await;
    if !(s == 200 && v.to_json().contains("b-only")) {
        wrong.push(format!("the hidden document after the delete by query: {s} {}", v.to_json().chars().take(160).collect::<String>()));
    }
    assert!(wrong.is_empty(), "a restriction merged away:\n{}", wrong.join("\n"));
}

/// The bit sets a segment keeps for filters (zero-count buckets, join sides, the knn
/// pre-filter, a function score's filters) are the segment's, shared by every request. They
/// are kept by what a filter matches, never by its text: a reader's own filter that prints as
/// its restriction (a `term` on a runtime field of its request, named and valued to print the
/// restriction's text) is never what the restriction's buckets are counted over, whoever sent
/// it first; and a filter on a runtime field is counted anew after the field is redefined.
#[tokio::test]
async fn a_cached_filter_never_answers_for_a_restriction_of_its_text() {
    let c = Cluster::in_memory("rs").await;
    let role = r#"{"indices":[{"names":["bc","bd"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}]}"#;
    let mapping = r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"}}}}"#;
    let mut setup = vec![("PUT", "/_security/role/bt".to_string(), role), ("PUT", "/_security/user/bt".to_string(), r#"{"password":"bt-password-1","roles":["bt"]}"#)];
    for index in ["bc", "bd", "be"] {
        setup.push(("PUT", format!("/{index}"), mapping));
        setup.push(("PUT", format!("/{index}/_doc/a?refresh=true"), r#"{"tenant":"a","note":"a-only"}"#));
        setup.push(("PUT", format!("/{index}/_doc/b?refresh=true"), r#"{"tenant":"b","note":"b-only"}"#));
    }
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, &u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    // The restriction's filter prints `(tenant:a)~1` (the set's `should` of its one query). A
    // `term` on a runtime field prints `field:value`: field `(tenant`, value `a)~1`.
    let seed = r#"{"runtime_mappings":{"(tenant":{"type":"keyword","script":"emit('a)~1')"}},"query":{"function_score":{"query":{"match_all":{}},"functions":[{"filter":{"term":{"(tenant":"a)~1"}},"weight":2}]}}}"#;
    let zero = |field: &str| format!(r#"{{"size":0,"aggs":{{"t":{{"terms":{{"field":"{field}","min_doc_count":0}}}}}}}}"#);
    let keys = |v: &Value| -> Vec<String> {
        let buckets = v.pointer(&["aggregations", "t", "buckets"]).and_then(Value::as_array).cloned().unwrap_or_default();
        buckets.iter().filter_map(|b| b.get("key").map(Value::to_es_string)).collect()
    };
    // The reader's own request first in each segment (`bc`), and another caller's (`bd`).
    for (index, seeder) in [("bc", Some("bt")), ("bd", None)] {
        let (s, v) = call(&c, "POST", &format!("/{index}/_search"), seed, seeder).await;
        assert!(s == 200 && v.to_json().contains("a-only"), "the seeding request on {index}: {s} {}", v.to_json());
        for (field, own) in [("note", "a-only"), ("tenant", "a")] {
            let (s, v) = call(&c, "POST", &format!("/{index}/_search"), &zero(field), Some("bt")).await;
            assert!(s == 200 && keys(&v) == [own], "{index}, zero-count buckets of [{field}] after the seeding request: {s} {}", v.to_json());
        }
        let (s, v) = call(&c, "POST", &format!("/{index}/_search"), r#"{"query":{"match_all":{}}}"#, Some("bt")).await;
        assert!(s == 200 && v.to_json().contains("a-only") && !v.to_json().contains("b-only"), "{index}, match_all after it: {s} {}", v.to_json());
    }
    // A filter on a mapping runtime field, then the field redefined: the same request's filter
    // matches what the field says now (the text of the filter is the same, what it matches isn't).
    let hidden = |script: &str| format!(r#"{{"runtime":{{"hidden":{{"type":"keyword","script":{{"source":"{script}"}}}}}}}}"#);
    let boosted = r#"{"query":{"function_score":{"query":{"match_all":{}},"functions":[{"filter":{"term":{"hidden":"no"}},"weight":2}]}}}"#;
    let scores = |v: &Value| -> Vec<(String, String)> {
        let hits = v.pointer(&["hits", "hits"]).and_then(Value::as_array).cloned().unwrap_or_default();
        let mut out: Vec<(String, String)> = hits.iter().map(|h| (h.get("_id").map(Value::to_es_string).unwrap_or_default(), h.get("_score").map(Value::to_json).unwrap_or_default())).collect();
        out.sort();
        out
    };
    let pair = |a: &str, b: &str| vec![("a".to_string(), a.to_string()), ("b".to_string(), b.to_string())];
    assert_eq!(call(&c, "PUT", "/be/_mapping", &hidden("emit('no')"), None).await.0, 200);
    let (s, v) = call(&c, "POST", "/be/_search", boosted, None).await;
    assert!(s == 200 && scores(&v) == pair("2.0", "2.0"), "before the field is redefined: {s} {}", v.to_json());
    assert_eq!(call(&c, "PUT", "/be/_mapping", &hidden("emit(doc['note'].value == 'b-only' ? 'yes' : 'no')"), None).await.0, 200);
    let (s, v) = call(&c, "POST", "/be/_search", boosted, None).await;
    assert!(s == 200 && scores(&v) == pair("2.0", "1.0"), "after the field is redefined: {s} {}", v.to_json());
    // The same for a restriction on a runtime field: its zero-count buckets are counted over
    // what the field says now, not over the bits of its text from before.
    let setup = [
        ("PUT", "/_security/role/bh", r#"{"indices":[{"names":["be"],"privileges":["read"],"query":{"term":{"hidden":"no"}}}]}"#.to_string()),
        ("PUT", "/_security/user/bh", r#"{"password":"bh-password-1","roles":["bh"]}"#.to_string()),
        ("PUT", "/be/_mapping", hidden("emit('no')")),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, &b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let (s, v) = call(&c, "POST", "/be/_search", &zero("note"), Some("bh")).await;
    assert!(s == 200 && keys(&v) == ["a-only", "b-only"], "a restriction on the runtime field, before: {s} {}", v.to_json());
    assert_eq!(call(&c, "PUT", "/be/_mapping", &hidden("emit(doc['note'].value == 'b-only' ? 'yes' : 'no')"), None).await.0, 200);
    let (s, v) = call(&c, "POST", "/be/_search", r#"{"query":{"match_all":{}}}"#, Some("bh")).await;
    assert!(s == 200 && v.to_json().contains("a-only") && !v.to_json().contains("b-only"), "its hits after the field is redefined: {s} {}", v.to_json());
    let (s, v) = call(&c, "POST", "/be/_search", &zero("note"), Some("bh")).await;
    assert!(s == 200 && keys(&v) == ["a-only"], "its zero-count buckets after the field is redefined: {s} {}", v.to_json());
}

/// A term-level restriction on an indexed field holds whatever the reader sends beside it: its
/// own term repeated, the hidden tenant's term, and a `term` whose field and value print as the
/// restriction's (`a` with `b:c`, `a:b` with `c`), on a field a reader that may also index maps
/// with one write.
#[tokio::test]
async fn a_term_restriction_on_an_indexed_field_holds() {
    let c = Cluster::in_memory("rs").await;
    let setup = [
        ("PUT", "/tt", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"},"a":{"type":"keyword"}}}}"#),
        ("PUT", "/tt/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","a":"x"}"#),
        ("PUT", "/tt/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","a":"b:c"}"#),
        ("PUT", "/_security/role/tt", r#"{"indices":[{"names":["tt"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/tt", r#"{"password":"tt-password-1","roles":["tt"]}"#),
        // `tw` may also index; its restriction hides the documents whose `a` is `b:c`.
        ("PUT", "/_security/role/tw", r#"{"indices":[{"names":["tt"],"privileges":["read","index"],"query":{"bool":{"must_not":{"term":{"a":"b:c"}}}}}]}"#),
        ("PUT", "/_security/user/tw", r#"{"password":"tw-password-1","roles":["tw"]}"#),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    // What `tt` sends, and whether the answer holds tenant a's document. Never tenant b's.
    let own = r#"{"term":{"tenant":"a"}}"#;
    let queries = [
        ("match_all", r#"{"match_all":{}}"#.to_string(), true),
        ("the restriction's own term", own.to_string(), true),
        ("its term in bool.filter", format!(r#"{{"bool":{{"filter":[{own}]}}}}"#), true),
        ("its term in bool.must", format!(r#"{{"bool":{{"must":[{own}]}}}}"#), true),
        ("its term negated", format!(r#"{{"bool":{{"must_not":[{own}]}}}}"#), false),
        ("the hidden tenant's term", r#"{"term":{"tenant":"b"}}"#.to_string(), false),
        ("both tenants' terms", r#"{"terms":{"tenant":["a","b"]}}"#.to_string(), true),
        ("either tenant's term", r#"{"bool":{"should":[{"term":{"tenant":"a"}},{"term":{"tenant":"b"}}]}}"#.to_string(), true),
    ];
    for (what, query, reads_a) in &queries {
        let body = format!(r#"{{"query":{query}}}"#);
        let (s, v) = call(&c, "POST", "/tt/_search", &body, Some("tt")).await;
        let t = v.to_json();
        assert!(s == 200 && t.contains("a-only") == *reads_a && !t.contains("b-only"), "{what}: {s} {t}");
        let (s, v) = call(&c, "POST", "/tt/_count", &body, Some("tt")).await;
        assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(i64::from(*reads_a)), "{what}, count: {s} {}", v.to_json());
    }
    let gets = (call(&c, "GET", "/tt/_doc/a", "", Some("tt")).await, call(&c, "GET", "/tt/_doc/b", "", Some("tt")).await);
    assert!(gets.0.0 == 200 && gets.1.0 == 404 && !gets.1.1.to_json().contains("b-only"), "gets: {} / {}", gets.0.1.to_json(), gets.1.1.to_json());
    // `tw` maps a field named `a:b` with one write. A `term` on it with `c` prints `a:b:c`,
    // as the restriction's `term` on `a` with `b:c` does: it is still another clause.
    let (s, v) = call(&c, "PUT", "/tt/_doc/w", r#"{"a:b":"zzz","note":"w-only"}"#, Some("tw")).await;
    assert!(s < 300, "the write that maps [a:b]: {s} {}", v.to_json());
    assert!(call(&c, "POST", "/tt/_refresh", "", None).await.0 < 300);
    let (s, v) = call(&c, "GET", "/tt/_mapping", "", None).await;
    assert!(s == 200 && v.to_json().contains(r#""a:b""#), "[a:b] is mapped: {s} {}", v.to_json());
    let twin = r#"{"bool":{"must_not":{"term":{"a:b":"c"}}}}"#;
    for (what, query) in [("match_all", r#"{"match_all":{}}"#.to_string()), ("a term that prints as the restriction's", twin.to_string()), ("it in bool.filter", format!(r#"{{"bool":{{"filter":[{twin}]}}}}"#))] {
        let body = format!(r#"{{"query":{query}}}"#);
        let (s, v) = call(&c, "POST", "/tt/_search", &body, Some("tw")).await;
        let t = v.to_json();
        assert!(s == 200 && t.contains("a-only") && t.contains("w-only") && !t.contains("b-only"), "{what}: {s} {t}");
        let (s, v) = call(&c, "POST", "/tt/_count", &body, Some("tw")).await;
        assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(2), "{what}, count: {s} {}", v.to_json());
    }
    let (s, v) = call(&c, "GET", "/tt/_doc/b", "", Some("tw")).await;
    assert!(s == 404 && !v.to_json().contains("b-only"), "tw, get b: {s} {}", v.to_json());
    // A highlight marks the terms of the reader's query, never its restriction's: with
    // `require_field_match: false` the role's `tenant: a` would be marked in `tenant` too.
    let marked = r#"{"query":{"term":{"note":"a-only"}},"highlight":{"require_field_match":false,"fields":{"*":{}}}}"#;
    let (s, v) = call(&c, "POST", "/tt/_search", marked, Some("tt")).await;
    let t = v.to_json();
    assert!(s == 200 && t.contains(r#""note":["<em>a-only</em>"]"#) && !t.contains("<em>a</em>"), "highlight: {s} {t}");
}

/// A reader under a document restriction changes no runtime field of the index, whatever it
/// holds beside its role query: a restriction reads runtime fields, so redefining one (or
/// removing it, or mapping an indexed field under its name) would decide what the reader sees.
#[tokio::test]
async fn a_restricted_reader_changes_no_runtime_field() {
    let c = Cluster::in_memory("rs").await;
    let setup = [
        ("PUT", "/g", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"}},"runtime":{"hidden":{"type":"keyword","script":{"source":"emit(doc['note'].value == 'b-only' ? 'yes' : 'no')"}},"comp":{"type":"composite","script":{"source":"emit(['flag': 'x'])"},"fields":{"flag":{"type":"keyword"}}},"msg.template_id":{"type":"keyword"},"obj.flag":{"type":"keyword"}}}}"#),
        ("PUT", "/g/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only"}"#),
        ("PUT", "/g/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only"}"#),
        ("PUT", "/_security/role/mg", r#"{"indices":[{"names":["g"],"privileges":["read","manage"],"query":{"term":{"hidden":"no"}}}]}"#),
        ("PUT", "/_security/user/mg", r#"{"password":"mg-password-1","roles":["mg"]}"#),
        // `mo` manages the index and reads every document of it.
        ("PUT", "/_security/role/mo", r#"{"indices":[{"names":["g"],"privileges":["read","manage"]}]}"#),
        ("PUT", "/_security/user/mo", r#"{"password":"mo-password-1","roles":["mo"]}"#),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let all = r#"{"query":{"match_all":{}}}"#;
    let reads_a_only = |what: &str, (s, v): (u16, Value)| {
        let t = v.to_json();
        assert!(s == 200 && t.contains("a-only") && !t.contains("b-only"), "{what}: {s} {t}");
    };
    reads_a_only("before", call(&c, "POST", "/g/_search", all, Some("mg")).await);
    let refused = [
        ("the field redefined", r#"{"runtime":{"hidden":{"type":"keyword","script":{"source":"emit('no')"}}}}"#),
        ("the field removed", r#"{"runtime":{"hidden":null}}"#),
        ("another runtime field", r#"{"runtime":{"other":{"type":"keyword"}}}"#),
        ("an indexed field under its name", r#"{"properties":{"hidden":{"type":"keyword"}}}"#),
        ("an indexed field under a composite's sub-field", r#"{"properties":{"comp":{"properties":{"flag":{"type":"keyword"}}}}}"#),
        // Fields no property path spells: a sub-field a type makes, a flattened field's key,
        // a field alias.
        ("a pattern_text whose template_id is under one", r#"{"properties":{"msg":{"type":"pattern_text"}}}"#),
        ("a flattened field whose key is under one", r#"{"properties":{"obj":{"type":"flattened"}}}"#),
        ("a field alias under its name", r#"{"properties":{"hidden":{"type":"alias","path":"note"}}}"#),
        ("the mapping wrapped in its type", r#"{"_doc":{"runtime":{"hidden":{"type":"keyword","script":{"source":"emit('no')"}}}}}"#),
        // Refused as sent, whatever it would change: an empty section changes nothing.
        ("an empty runtime section", r#"{"runtime":{}}"#),
        // A dynamic template that maps runtime fields: one write would make its script the field.
        ("a dynamic template with a runtime script", r#"{"dynamic_templates":[{"f":{"match":"flag","runtime":{"type":"keyword","script":{"source":"emit('no')"}}}}]}"#),
    ];
    for (what, body) in refused {
        let (s, v) = call(&c, "PUT", "/g/_mapping", body, Some("mg")).await;
        assert!(s == 403 && v.to_json().contains("document restriction"), "{what}: {s} {}", v.to_json());
        reads_a_only(what, call(&c, "POST", "/g/_search", all, Some("mg")).await);
    }
    // Any other mapping update is the reader's to make, as its `manage` says. A pass-through
    // object's leaf whose bare name is the runtime field's is one: the bare name stays the
    // runtime field's, so the restriction reads what it read.
    for body in [
        r#"{"properties":{"extra":{"type":"keyword"}}}"#,
        r#"{"dynamic_templates":[{"s":{"match_mapping_type":"string","mapping":{"type":"keyword"}}}]}"#,
        r#"{"properties":{"attrs":{"type":"passthrough","priority":10,"properties":{"hidden":{"type":"keyword"}}}}}"#,
    ] {
        let (s, v) = call(&c, "PUT", "/g/_mapping", body, Some("mg")).await;
        assert_eq!(s, 200, "{body}: {}", v.to_json());
        reads_a_only(body, call(&c, "POST", "/g/_search", all, Some("mg")).await);
    }
    // And whoever reads every document changes the index's runtime fields as before.
    for body in [r#"{"runtime":{"another":{"type":"keyword"}}}"#, r#"{"dynamic_templates":[{"f":{"match":"flag","runtime":{"type":"keyword"}}}]}"#, r#"{"properties":{"msg":{"type":"pattern_text"}}}"#] {
        let (s, v) = call(&c, "PUT", "/g/_mapping", body, Some("mo")).await;
        assert_eq!(s, 200, "{body}: {}", v.to_json());
    }

    // The same for an index the reader makes: `mc` reads `n-*` under a role query and may
    // create indices there; `mu` may too, and reads every document. An index template gives
    // `n-t-*` a runtime field.
    let setup = [
        ("PUT", "/_security/role/mc", r#"{"indices":[{"names":["n-*"],"privileges":["read","create_index","manage"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/mc", r#"{"password":"mc-password-1","roles":["mc"]}"#),
        ("PUT", "/_security/role/mu", r#"{"indices":[{"names":["n-*"],"privileges":["read","create_index"]}]}"#),
        ("PUT", "/_security/user/mu", r#"{"password":"mu-password-1","roles":["mu"]}"#),
        ("PUT", "/_index_template/n-t", r#"{"index_patterns":["n-t-*"],"template":{"mappings":{"runtime":{"tenant":{"type":"keyword","script":{"source":"emit('a')"}}}}}}"#),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let shadowed = r#"{"mappings":{"runtime":{"tenant":{"type":"keyword","script":{"source":"emit('a')"}}}}}"#;
    let templated = r#"{"mappings":{"dynamic_templates":[{"f":{"match":"tenant","runtime":{"type":"keyword","script":{"source":"emit('a')"}}}}]}}"#;
    for (what, index, body) in [("a runtime field in its body", "n-new", shadowed), ("a runtime dynamic template in its body", "n-dyn", templated), ("its own runtime field beside a template's", "n-t-0", shadowed)] {
        let (s, v) = call(&c, "PUT", &format!("/{index}"), body, Some("mc")).await;
        assert!(s == 403 && v.to_json().contains("document restriction"), "creating an index with {what}: {s} {}", v.to_json());
        let (s, v) = call(&c, "GET", &format!("/{index}"), "", None).await;
        assert_eq!(s, 404, "the refused index [{index}] isn't there: {}", v.to_json());
    }
    // A runtime field an index template gives the index is its administrator's, not the
    // caller's: the create goes through, as on Elasticsearch.
    let (s, v) = call(&c, "PUT", "/n-t-1", "", Some("mc")).await;
    assert_eq!(s, 200, "an index whose runtime field is a template's: {}", v.to_json());
    let (s, v) = call(&c, "GET", "/n-t-1/_mapping", "", None).await;
    assert!(s == 200 && v.to_json().contains(r#""runtime""#), "the template's runtime field is there: {s} {}", v.to_json());
    let (s, v) = call(&c, "PUT", "/n-plain", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"}}}}"#, Some("mc")).await;
    assert_eq!(s, 200, "a plain index is the reader's to make: {}", v.to_json());
    // The index it made isn't its to change that way afterwards either.
    let (s, v) = call(&c, "PUT", "/n-plain/_mapping", r#"{"runtime":{"tenant":{"type":"keyword","script":{"source":"emit('a')"}}}}"#, Some("mc")).await;
    assert!(s == 403, "a runtime field on the index it made: {s} {}", v.to_json());
    for (index, body) in [("n-free", shadowed), ("n-t-2", "")] {
        let (s, v) = call(&c, "PUT", &format!("/{index}"), body, Some("mu")).await;
        assert_eq!(s, 200, "a creator that reads every document, [{index}]: {}", v.to_json());
    }
    // The owner writes both tenants' documents into the index the reader made: it reads its own.
    for (id, doc) in [("a", r#"{"tenant":"a","note":"a-only"}"#), ("b", r#"{"tenant":"b","note":"b-only"}"#)] {
        assert!(call(&c, "PUT", &format!("/n-plain/_doc/{id}?refresh=true"), doc, None).await.0 < 300);
    }
    reads_a_only("the index it made", call(&c, "POST", "/n-plain/_search", all, Some("mc")).await);
}

/// A rollover makes an index as a create does: a caller whose reads of the new index would be
/// under a document restriction rolls over with no runtime field or runtime dynamic template
/// of its own body, and a refused rollover makes nothing. A body without one is the reader's
/// to send, and whoever reads every document rolls over as before.
#[tokio::test]
async fn a_restricted_reader_rolls_over_with_no_runtime_field_of_its_own() {
    let c = Cluster::in_memory("rs").await;
    let setup = [
        ("PUT", "/rp-000001", r#"{"aliases":{"rp":{"is_write_index":true}},"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"}}}}"#),
        ("PUT", "/rp/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only"}"#),
        ("PUT", "/rp/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only"}"#),
        ("PUT", "/_security/role/rr", r#"{"indices":[{"names":["rp*"],"privileges":["read","manage"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/rr", r#"{"password":"rr-password-1","roles":["rr"]}"#),
        ("PUT", "/_security/role/ru", r#"{"indices":[{"names":["rp*"],"privileges":["read","manage"]}]}"#),
        ("PUT", "/_security/user/ru", r#"{"password":"ru-password-1","roles":["ru"]}"#),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let shadowed = r#"{"mappings":{"runtime":{"tenant":{"type":"keyword","script":{"source":"emit('a')"}}}}}"#;
    let templated = r#"{"mappings":{"dynamic_templates":[{"f":{"match":"tenant","runtime":{"type":"keyword","script":{"source":"emit('a')"}}}}]}}"#;
    for (what, uri, body) in [
        ("a runtime field in its body", "/rp/_rollover", shadowed),
        ("a runtime dynamic template in its body", "/rp/_rollover", templated),
        ("a runtime field, to a name it chose", "/rp/_rollover/rp-mine", shadowed),
    ] {
        let (s, v) = call(&c, "POST", uri, body, Some("rr")).await;
        assert!(s == 403 && v.to_json().contains("document restriction"), "a rollover with {what}: {s} {}", v.to_json());
        // Nothing was made: the alias still has its one index.
        let (s, v) = call(&c, "GET", "/_alias/rp", "", None).await;
        let t = v.to_json();
        assert!(s == 200 && t.contains("rp-000001") && !t.contains("rp-000002") && !t.contains("rp-mine"), "after a refused rollover with {what}: {s} {t}");
    }
    // A body with no runtime field is the reader's to roll over with, and the owner's documents
    // in the index it made are read under its restriction.
    let (s, v) = call(&c, "POST", "/rp/_rollover", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"}}}}"#, Some("rr")).await;
    assert!(s == 200 && v.get("rolled_over").and_then(Value::as_bool) == Some(true), "a plain rollover: {s} {}", v.to_json());
    for (id, doc) in [("a2", r#"{"tenant":"a","note":"a-new"}"#), ("b2", r#"{"tenant":"b","note":"b-new"}"#)] {
        assert!(call(&c, "PUT", &format!("/rp/_doc/{id}?refresh=true"), doc, None).await.0 < 300);
    }
    let (s, v) = call(&c, "POST", "/rp/_search", r#"{"query":{"match_all":{}}}"#, Some("rr")).await;
    let t = v.to_json();
    assert!(s == 200 && t.contains("a-only") && t.contains("a-new") && !t.contains("b-only") && !t.contains("b-new"), "the index it rolled over to: {s} {t}");
    // Whoever reads every document rolls over with a runtime field as before.
    let (s, v) = call(&c, "POST", "/rp/_rollover", shadowed, Some("ru")).await;
    assert!(s == 200 && v.get("rolled_over").and_then(Value::as_bool) == Some(true), "a rollover by a caller that reads every document: {s} {}", v.to_json());
}

async fn set_up(c: &Cluster, steps: &[(&str, &str, &str)]) {
    for (m, u, b) in steps {
        let (s, v) = call(c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
}

const MATCH_ALL: &str = r#"{"query":{"match_all":{}}}"#;
const TENANT_NOTE: &str = r#""tenant":{"type":"keyword"},"note":{"type":"keyword"}"#;
const DOC_A: &str = r#"{"@timestamp":"2026-01-01T00:00:00Z","tenant":"a","note":"a-only"}"#;
const DOC_B: &str = r#"{"@timestamp":"2026-01-01T00:00:01Z","tenant":"b","note":"b-only"}"#;
/// The owner's runtime field: `yes` of tenant b's documents.
const HIDDEN_OF_B: &str = r#"{"hidden":{"type":"keyword","script":{"source":"emit(doc['tenant'].value == 'b' ? 'yes' : 'no')"}}}"#;
/// The reader's: `no` of every document.
const HIDDEN_OF_NONE: &str = r#"{"hidden":{"type":"keyword","script":{"source":"emit('no')"}}}"#;
const NOT_HIDDEN: &str = r#"{"bool":{"must_not":{"term":{"hidden":"yes"}}}}"#;

fn reads_only_a(what: &str, (s, v): (u16, Value)) {
    let t = v.to_json();
    assert!(s == 200 && t.contains("a-only") && !t.contains("b-only") && !t.contains("b-new"), "{what}: {s} {t}");
}

fn refused(what: &str, (s, v): &(u16, Value)) {
    assert!(*s == 403 && v.to_json().contains("document restriction"), "{what}: {s} {}", v.to_json());
}

fn basic(user: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{user}-password-1")))
}

/// A request with the headers given: an API key's, a run-as.
async fn call_with(c: &Cluster, method: &str, uri: &str, body: &str, headers: &[(&str, String)]) -> (u16, Value) {
    let mut req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    for (k, v) in headers {
        req.headers.push(((*k).into(), v.clone()));
    }
    let r = search_es::handle(c, req).await;
    (r.status, parse(&r.body).ok().flatten().unwrap_or(Value::Null))
}

/// A rollover by a caller that reads the alias (or the data stream) under a restriction and
/// is named no index: the index it makes is read as the one it rolls over from is, so its
/// body defines no runtime field either.
#[tokio::test]
async fn a_rollover_through_an_alias_the_role_names_takes_no_runtime_field() {
    let c = Cluster::in_memory("rs").await;
    set_up(&c, &[
        ("PUT", "/rl-000001", &format!(r#"{{"aliases":{{"rl":{{"is_write_index":true}}}},"mappings":{{"properties":{{{TENANT_NOTE}}}}}}}"#)),
        ("PUT", "/rl/_doc/a?refresh=true", DOC_A),
        ("PUT", "/_security/role/rl", r#"{"indices":[{"names":["rl"],"privileges":["read","manage"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/rl", r#"{"password":"rl-password-1","roles":["rl"]}"#),
    ])
    .await;
    let (s, v) = call(&c, "POST", "/rl/_rollover", r#"{"mappings":{"runtime":{"tenant":{"type":"keyword","script":{"source":"emit('a')"}}}}}"#, Some("rl")).await;
    let refused = s == 403 && v.to_json().contains("document restriction");
    // Whatever it answered, the owner's next documents are read under the restriction.
    for doc in [DOC_A, DOC_B] {
        assert!(call(&c, "POST", "/rl/_doc?refresh=true", doc, None).await.0 < 300);
    }
    reads_only_a("the alias after the rollover", call(&c, "POST", "/rl/_search", MATCH_ALL, Some("rl")).await);
    assert!(refused, "a rollover with a runtime field by a role that names the alias: {s} {}", v.to_json());
}

/// A data stream's own mappings (`PUT _data_stream/<name>/_mappings`) are every later backing
/// index's: a caller that reads the stream under a restriction gives it no runtime field.
#[tokio::test]
async fn a_restricted_reader_gives_a_data_stream_no_runtime_field() {
    let c = Cluster::in_memory("rs").await;
    set_up(&c, &[
        ("PUT", "/_index_template/ds", &format!(r#"{{"index_patterns":["logs-ds-*"],"data_stream":{{}},"priority":500,"template":{{"mappings":{{"properties":{{{TENANT_NOTE}}},"runtime":{HIDDEN_OF_B}}}}}}}"#)),
        ("PUT", "/_data_stream/logs-ds-app", ""),
        ("POST", "/logs-ds-app/_doc?refresh=true", DOC_A),
        ("POST", "/logs-ds-app/_doc?refresh=true", DOC_B),
        ("PUT", "/_security/role/ds", &format!(r#"{{"indices":[{{"names":["logs-ds-*"],"privileges":["read","manage"],"query":{NOT_HIDDEN}}}]}}"#)),
        ("PUT", "/_security/user/ds", r#"{"password":"ds-password-1","roles":["ds"]}"#),
        ("PUT", "/_security/role/du", r#"{"indices":[{"names":["logs-ds-*"],"privileges":["read","manage"]}]}"#),
        ("PUT", "/_security/user/du", r#"{"password":"du-password-1","roles":["du"]}"#),
    ])
    .await;
    reads_only_a("before", call(&c, "POST", "/logs-ds-app/_search", MATCH_ALL, Some("ds")).await);
    let (s, v) = call(&c, "PUT", "/_data_stream/logs-ds-app/_mappings", &format!(r#"{{"runtime":{HIDDEN_OF_NONE}}}"#), Some("ds")).await;
    let refused = s == 403 && v.to_json().contains("document restriction");
    assert!(call(&c, "POST", "/logs-ds-app/_rollover", "", Some("ds")).await.0 == 200);
    for doc in [DOC_A, DOC_B] {
        assert!(call(&c, "POST", "/logs-ds-app/_doc?refresh=true", doc, None).await.0 < 300);
    }
    reads_only_a("the stream after its mappings and a rollover", call(&c, "POST", "/logs-ds-app/_search", MATCH_ALL, Some("ds")).await);
    assert!(refused, "a data stream's mappings with a runtime field, by a restricted reader: {s} {}", v.to_json());
    // Whoever reads every document sets them as before.
    let (s, v) = call(&c, "PUT", "/_data_stream/logs-ds-app/_mappings", r#"{"runtime":{"other":{"type":"keyword"}}}"#, Some("du")).await;
    assert_eq!(s, 200, "{}", v.to_json());
}

/// An index a restricted caller makes over a template's runtime field: its own body maps no
/// indexed field under that field's name (the restriction would read the indexed one, which
/// no document holds, in the runtime field's place).
#[tokio::test]
async fn a_create_body_maps_nothing_under_a_templates_runtime_field() {
    let c = Cluster::in_memory("rs").await;
    set_up(&c, &[
        ("PUT", "/_index_template/th", &format!(r#"{{"index_patterns":["th-*"],"template":{{"mappings":{{"properties":{{{TENANT_NOTE}}},"runtime":{HIDDEN_OF_B}}}}}}}"#)),
        ("PUT", "/th-000001", r#"{"aliases":{"th":{"is_write_index":true}}}"#),
        ("PUT", "/_security/role/th", &format!(r#"{{"indices":[{{"names":["th*"],"privileges":["read","create_index","manage"],"query":{NOT_HIDDEN}}}]}}"#)),
        ("PUT", "/_security/user/th", r#"{"password":"th-password-1","roles":["th"]}"#),
    ])
    .await;
    let under = r#"{"mappings":{"properties":{"hidden":{"type":"keyword"}}}}"#;
    let (s, v) = call(&c, "PUT", "/th-1", under, Some("th")).await;
    let create_refused = s == 403 && v.to_json().contains("document restriction");
    let (rs, rv) = call(&c, "POST", "/th/_rollover", under, Some("th")).await;
    let rollover_refused = rs == 403 && rv.to_json().contains("document restriction");
    for target in ["/th-1/_doc", "/th/_doc"] {
        for doc in [DOC_A, DOC_B] {
            assert!(call(&c, "POST", &format!("{target}?refresh=true"), doc, None).await.0 < 300);
        }
    }
    reads_only_a("the index it made", call(&c, "POST", "/th-1/_search", MATCH_ALL, Some("th")).await);
    reads_only_a("the index it rolled over to", call(&c, "POST", "/th/_search", MATCH_ALL, Some("th")).await);
    assert!(create_refused && rollover_refused, "a create: {s} {}; a rollover: {rs} {}", v.to_json(), rv.to_json());
}

/// A write maps a `passthrough` object's new leaf whose bare name is a runtime field's, as
/// Elasticsearch does (`fixtures/rest/passthrough_runtime_name.json`): the leaf is searched by
/// its full path, and the bare name stays the runtime field's, so a restriction on the runtime
/// field reads what it read. The reader's own write says `yes` in the leaf of a document the
/// runtime field says `no` of.
#[tokio::test]
async fn a_passthrough_leaf_under_a_runtime_fields_name_leaves_the_name_its() {
    let c = Cluster::in_memory("rs").await;
    set_up(&c, &[
        ("PUT", "/pw", &format!(r#"{{"mappings":{{"runtime":{HIDDEN_OF_B},"properties":{{{TENANT_NOTE},"attrs":{{"type":"passthrough","priority":10,"dynamic":true}}}}}}}}"#)),
        ("PUT", "/pw/_doc/a?refresh=true", DOC_A),
        ("PUT", "/pw/_doc/b?refresh=true", DOC_B),
        ("PUT", "/_security/role/pw", &format!(r#"{{"indices":[{{"names":["pw"],"privileges":["read","index"],"query":{NOT_HIDDEN}}}]}}"#)),
        ("PUT", "/_security/user/pw", r#"{"password":"pw-password-1","roles":["pw"]}"#),
    ])
    .await;
    reads_only_a("before", call(&c, "POST", "/pw/_search", MATCH_ALL, Some("pw")).await);
    let (s, v) = call(&c, "PUT", "/pw/_doc/w?refresh=true", r#"{"tenant":"a","note":"w-only","attrs":{"hidden":"yes"}}"#, Some("pw")).await;
    assert!(s < 300, "the reader's own write: {s} {}", v.to_json());
    // The leaf is mapped, and searched by its full path.
    let (s, v) = call(&c, "GET", "/pw/_mapping", "", None).await;
    assert!(s == 200 && v.pointer(&["pw", "mappings", "properties", "attrs", "properties", "hidden"]).is_some(), "the leaf is mapped: {s} {}", v.to_json());
    let seen = |(s, v): (u16, Value)| -> Vec<&'static str> {
        let t = v.to_json();
        assert_eq!(s, 200, "{t}");
        ["a-only", "b-only", "w-only"].into_iter().filter(|n| t.contains(n)).collect()
    };
    let by = |field: &str, value: &str| format!(r#"{{"query":{{"term":{{"{field}":"{value}"}}}}}}"#);
    assert_eq!(seen(call(&c, "POST", "/pw/_search", &by("attrs.hidden", "yes"), None).await), ["w-only"], "the leaf by its full path");
    // The bare name is the runtime field's, for whoever asks.
    assert_eq!(seen(call(&c, "POST", "/pw/_search", &by("hidden", "yes"), None).await), ["b-only"], "the bare name, yes");
    assert_eq!(seen(call(&c, "POST", "/pw/_search", &by("hidden", "no"), None).await), ["a-only", "w-only"], "the bare name, no");
    // So the reader's restriction reads the runtime field: its own write shows, and the
    // hidden tenant's document doesn't, by a search, a count and a get.
    assert_eq!(seen(call(&c, "POST", "/pw/_search", MATCH_ALL, Some("pw")).await), ["a-only", "w-only"], "the reader after its write");
    let (s, v) = call(&c, "POST", "/pw/_count", MATCH_ALL, Some("pw")).await;
    assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(2), "the reader's count: {s} {}", v.to_json());
    assert_eq!(call(&c, "GET", "/pw/_doc/b", "", Some("pw")).await.0, 404, "the hidden document by id");
    // Zero-count buckets list the terms of the documents the reader sees.
    let (s, v) = call(&c, "POST", "/pw/_search", r#"{"size":0,"aggs":{"t":{"terms":{"field":"note","min_doc_count":0}}}}"#, Some("pw")).await;
    let t = v.to_json();
    assert!(s == 200 && t.contains("a-only") && t.contains("w-only") && !t.contains("b-only"), "zero-count buckets: {s} {t}");
}

/// A name that isn't a field's own path reads another field once one is mapped over it: a
/// `passthrough` leaf's bare name (`hidden` for `attrs.hidden`) goes to a field or a field
/// alias of that path, or to a leaf of a pass-through object of a higher priority. A caller
/// whose reads are under a restriction maps none of them, in a mapping update or in the body
/// of an index it creates beside a template's fields (Elasticsearch maps each, and the reader
/// then reads every document: checked on 9.5.5). A write maps nothing at such a name, for
/// every writer, as on Elasticsearch. Whoever reads every document maps what it likes.
#[tokio::test]
async fn a_restricted_reader_changes_no_field_a_name_reads() {
    let c = Cluster::in_memory("rs").await;
    let leaf = r#""attrs":{"type":"passthrough","priority":10,"properties":{"hidden":{"type":"keyword"}}}"#;
    set_up(&c, &[
        ("PUT", "/pt", &format!(r#"{{"mappings":{{"properties":{{{TENANT_NOTE},{leaf},"more":{{"type":"passthrough","priority":20,"dynamic":true}}}}}}}}"#)),
        ("PUT", "/pt/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","attrs":{"hidden":"no"}}"#),
        ("PUT", "/pt/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","attrs":{"hidden":"yes"}}"#),
        ("PUT", "/_security/role/ptr", &format!(r#"{{"indices":[{{"names":["pt*"],"privileges":["read","index","manage","create_index"],"query":{NOT_HIDDEN}}}]}}"#)),
        ("PUT", "/_security/user/ptr", r#"{"password":"ptr-password-1","roles":["ptr"]}"#),
        ("PUT", "/_security/role/pto", r#"{"indices":[{"names":["pt*"],"privileges":["read","manage","create_index"]}]}"#),
        ("PUT", "/_security/user/pto", r#"{"password":"pto-password-1","roles":["pto"]}"#),
        // A template gives `pt-t-*` the leaf.
        ("PUT", "/_index_template/pt-t", &format!(r#"{{"index_patterns":["pt-t-*"],"priority":100,"template":{{"mappings":{{"properties":{{{TENANT_NOTE},{leaf}}}}}}}}}"#)),
    ])
    .await;
    reads_only_a("before", call(&c, "POST", "/pt/_search", MATCH_ALL, Some("ptr")).await);
    let over = [
        ("a field of the bare name", r#"{"properties":{"hidden":{"type":"keyword"}}}"#),
        ("a field alias of the bare name", r#"{"properties":{"hidden":{"type":"alias","path":"tenant"}}}"#),
        ("a pass-through object of a higher priority with the leaf", r#"{"properties":{"over":{"type":"passthrough","priority":30,"properties":{"hidden":{"type":"keyword"}}}}}"#),
        ("the leaf under a pass-through object of a higher priority that is there", r#"{"properties":{"more":{"type":"passthrough","priority":20,"properties":{"hidden":{"type":"keyword"}}}}}"#),
    ];
    for (what, body) in over {
        let (s, v) = call(&c, "PUT", "/pt/_mapping", body, Some("ptr")).await;
        assert!(s == 403 && v.to_json().contains("document restriction"), "{what}: {s} {}", v.to_json());
        reads_only_a(what, call(&c, "POST", "/pt/_search", MATCH_ALL, Some("ptr")).await);
    }
    // What leaves the name where it was is the reader's to map: another leaf, and the leaf
    // under a pass-through object of a lower priority.
    for body in [r#"{"properties":{"attrs":{"type":"passthrough","priority":10,"properties":{"other":{"type":"keyword"}}}}}"#, r#"{"properties":{"under":{"type":"passthrough","priority":5,"properties":{"hidden":{"type":"keyword"}}}}}"#] {
        let (s, v) = call(&c, "PUT", "/pt/_mapping", body, Some("ptr")).await;
        assert_eq!(s, 200, "{body}: {}", v.to_json());
        reads_only_a(body, call(&c, "POST", "/pt/_search", MATCH_ALL, Some("ptr")).await);
    }
    // A write of the bare name maps nothing (the value stays in `_source`), so the name reads
    // the leaf as before.
    let (s, v) = call(&c, "PUT", "/pt/_doc/w?refresh=true", r#"{"tenant":"a","note":"w-only","hidden":"x"}"#, Some("ptr")).await;
    assert!(s < 300, "the reader's write of the bare name: {s} {}", v.to_json());
    let (s, v) = call(&c, "GET", "/pt/_mapping", "", None).await;
    assert!(s == 200 && v.pointer(&["pt", "mappings", "properties", "hidden"]).is_none(), "the write mapped nothing at the bare name: {s} {}", v.to_json());
    let (s, v) = call(&c, "POST", "/pt/_search", MATCH_ALL, Some("ptr")).await;
    let t = v.to_json();
    assert!(s == 200 && t.contains("a-only") && t.contains("w-only") && !t.contains("b-only"), "after the reader's write of the bare name: {s} {t}");

    // An index the reader creates: its own body maps nothing over a name a template's leaf
    // answers to, and a refused create makes nothing.
    for (what, body) in [("a field of the bare name", over[0].1), ("a pass-through object of a higher priority with the leaf", over[2].1)] {
        let (s, v) = call(&c, "PUT", "/pt-t-1", &format!(r#"{{"mappings":{body}}}"#), Some("ptr")).await;
        assert!(s == 403 && v.to_json().contains("document restriction"), "creating an index with {what}: {s} {}", v.to_json());
        assert_eq!(call(&c, "GET", "/pt-t-1", "", None).await.0, 404, "the refused index isn't there");
    }
    let (s, v) = call(&c, "PUT", "/pt-t-1", r#"{"mappings":{"properties":{"extra":{"type":"keyword"}}}}"#, Some("ptr")).await;
    assert_eq!(s, 200, "an index with a field of its own beside the template's: {}", v.to_json());
    for (id, doc) in [("a", r#"{"tenant":"a","note":"a-only","attrs":{"hidden":"no"}}"#), ("b", r#"{"tenant":"b","note":"b-only","attrs":{"hidden":"yes"}}"#)] {
        assert!(call(&c, "PUT", &format!("/pt-t-1/_doc/{id}?refresh=true"), doc, None).await.0 < 300);
    }
    reads_only_a("the index it made", call(&c, "POST", "/pt-t-1/_search", MATCH_ALL, Some("ptr")).await);

    // Whoever reads every document maps a field of the bare name, in an update and in a create.
    let (s, v) = call(&c, "PUT", "/pt/_mapping", over[0].1, Some("pto")).await;
    assert_eq!(s, 200, "a field of the bare name, by a caller that reads every document: {}", v.to_json());
    let (s, v) = call(&c, "PUT", "/pt-t-2", &format!(r#"{{"mappings":{}}}"#, over[0].1), Some("pto")).await;
    assert_eq!(s, 200, "an index with a field of the bare name, by a caller that reads every document: {}", v.to_json());
}

/// A restriction's query reads two index settings when it is built: `index.query.default_field`
/// (the fields of a `query_string`, `simple_query_string` or `multi_match` that names none)
/// and `index.query_string.lenient`. A caller whose reads are under a restriction sets neither,
/// in a settings update, in the body of an index it creates, or in a template: a role's
/// `must_not` over a `query_string` would show every document once the default field is one
/// no document holds. Every other setting is its to change, and whoever reads every document
/// sets these as before.
#[tokio::test]
async fn a_restricted_reader_sets_nothing_its_restrictions_query_reads() {
    let c = Cluster::in_memory("rs").await;
    let not_bravo = r#"{"bool":{"must_not":{"query_string":{"query":"bravo"}}}}"#;
    let props = format!(r#"{{"properties":{{{TENANT_NOTE},"body":{{"type":"text"}}}}}}"#);
    set_up(&c, &[
        ("PUT", "/st", &format!(r#"{{"mappings":{props}}}"#)),
        ("PUT", "/st/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","body":"alpha"}"#),
        ("PUT", "/st/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","body":"bravo"}"#),
        ("PUT", "/_security/role/str", &format!(r#"{{"cluster":["manage_index_templates"],"indices":[{{"names":["st*"],"privileges":["read","manage","create_index"],"query":{not_bravo}}}]}}"#)),
        ("PUT", "/_security/user/str", r#"{"password":"str-password-1","roles":["str"]}"#),
        ("PUT", "/_security/role/sto", r#"{"cluster":["manage_index_templates"],"indices":[{"names":["st*"],"privileges":["read","manage","create_index"]}]}"#),
        ("PUT", "/_security/user/sto", r#"{"password":"sto-password-1","roles":["sto"]}"#),
    ])
    .await;
    reads_only_a("before", call(&c, "POST", "/st/_search", MATCH_ALL, Some("str")).await);
    let refused = [
        ("the default field", r#"{"index.query.default_field":"nope"}"#),
        ("the default field, nested", r#"{"index":{"query":{"default_field":["nope"]}}}"#),
        ("the default field, in a settings object", r#"{"settings":{"index.query.default_field":"nope"}}"#),
        ("the default field, without the prefix", r#"{"query.default_field":"nope"}"#),
        ("the default field reset", r#"{"index.query.default_field":null}"#),
        ("lenient", r#"{"index.query_string.lenient":true}"#),
        ("the default field beside another setting", r#"{"index.refresh_interval":"5s","index.query.default_field":"nope"}"#),
    ];
    for (what, body) in refused {
        let (s, v) = call(&c, "PUT", "/st/_settings", body, Some("str")).await;
        assert!(s == 403 && v.to_json().contains("document restriction"), "{what}: {s} {}", v.to_json());
        reads_only_a(what, call(&c, "POST", "/st/_search", MATCH_ALL, Some("str")).await);
    }
    let (s, v) = call(&c, "GET", "/st/_settings", "", None).await;
    assert!(s == 200 && !v.to_json().contains("default_field") && !v.to_json().contains("5s"), "nothing was set: {s} {}", v.to_json());
    // Any other setting is the reader's to change, as its `manage` says.
    let (s, v) = call(&c, "PUT", "/st/_settings", r#"{"index.refresh_interval":"5s"}"#, Some("str")).await;
    assert_eq!(s, 200, "another setting: {}", v.to_json());
    // An index it creates takes neither from its body, and a refused create makes nothing.
    for (what, settings) in [("the default field", r#"{"index.query.default_field":"nope"}"#), ("lenient", r#"{"index":{"query_string":{"lenient":true}}}"#)] {
        let (s, v) = call(&c, "PUT", "/st-new", &format!(r#"{{"settings":{settings},"mappings":{props}}}"#), Some("str")).await;
        assert!(s == 403 && v.to_json().contains("document restriction"), "creating an index with {what}: {s} {}", v.to_json());
        assert_eq!(call(&c, "GET", "/st-new", "", None).await.0, 404, "the refused index isn't there");
    }
    let (s, v) = call(&c, "PUT", "/st-new", &format!(r#"{{"settings":{{"index.number_of_replicas":0}},"mappings":{props}}}"#), Some("str")).await;
    assert_eq!(s, 200, "an index with other settings: {}", v.to_json());
    // Nor does a template it writes, whatever its cluster privileges.
    for (what, uri, body) in [
        ("an index template", "/_index_template/st-mine", r#"{"index_patterns":["st-t-*"],"priority":500,"template":{"settings":{"index.query.default_field":"nope"}}}"#),
        ("a component template", "/_component_template/st-mine", r#"{"template":{"settings":{"index":{"query":{"default_field":"nope"}}}}}"#),
        ("a legacy template", "/_template/st-mine", r#"{"index_patterns":["st-l-*"],"settings":{"index.query.default_field":"nope"}}"#),
    ] {
        let (s, v) = call(&c, "PUT", uri, body, Some("str")).await;
        assert!(s == 403 && v.to_json().contains("document restriction"), "{what}: {s} {}", v.to_json());
        let (s, v) = call(&c, "PUT", &uri.replace("st-mine", "st-theirs"), body, Some("sto")).await;
        assert_eq!(s, 200, "{what}, by a caller that reads every document: {}", v.to_json());
    }
    // Whoever reads every document sets them as before; the reader's restriction then reads
    // what that caller chose.
    let (s, v) = call(&c, "PUT", "/st/_settings", r#"{"index.query.default_field":"body"}"#, Some("sto")).await;
    assert_eq!(s, 200, "the default field, by a caller that reads every document: {}", v.to_json());
    reads_only_a("after an unrestricted caller's default field", call(&c, "POST", "/st/_search", MATCH_ALL, Some("str")).await);
}

/// #2722: two multi-term filters of one field and one pattern are one cache identity whatever
/// their rewrite method, and a top-terms rewrite matches fewer documents. A reader's own wider
/// filter never answers for its restriction.
#[tokio::test]
async fn a_multi_term_filter_of_another_rewrite_never_answers_for_a_restriction() {
    let c = Cluster::in_memory("rs").await;
    let narrow = r#"{"prefix":{"tenant":{"value":"a","rewrite":"top_terms_1"}}}"#;
    let nobody = r#"{"term":{"tenant":"zz"}}"#;
    set_up(&c, &[
        ("PUT", "/ci", &format!(r#"{{"settings":{{"number_of_shards":1}},"mappings":{{"properties":{{{TENANT_NOTE}}}}}}}"#)),
        ("PUT", "/ci/_doc/a?refresh=true", r#"{"tenant":"aa","note":"a-only"}"#),
        ("PUT", "/ci/_doc/b?refresh=true", r#"{"tenant":"ab","note":"b-only"}"#),
        // Two entries: the set is a `bool.should` of two clauses, which no rewrite collapses.
        ("PUT", "/_security/role/ci", &format!(r#"{{"indices":[{{"names":["ci"],"privileges":["read"],"query":{narrow}}},{{"names":["ci"],"privileges":["read"],"query":{nobody}}}]}}"#)),
        ("PUT", "/_security/user/ci", r#"{"password":"ci-password-1","roles":["ci"]}"#),
    ])
    .await;
    reads_only_a("before", call(&c, "POST", "/ci/_search", MATCH_ALL, Some("ci")).await);
    let wide = format!(r#"{{"query":{{"function_score":{{"query":{{"match_all":{{}}}},"functions":[{{"filter":{{"bool":{{"should":[{{"prefix":{{"tenant":"a"}}}},{nobody}],"minimum_should_match":1}}}},"weight":2}}]}}}}}}"#);
    reads_only_a("the reader's wider filter", call(&c, "POST", "/ci/_search", &wide, Some("ci")).await);
    let (s, v) = call(&c, "POST", "/ci/_search", r#"{"size":0,"aggs":{"t":{"terms":{"field":"note","min_doc_count":0}}}}"#, Some("ci")).await;
    let t = v.to_json();
    assert!(s == 200 && t.contains("a-only") && !t.contains("b-only"), "zero-count buckets after the reader's wider filter: {s} {t}");
}

/// A caller with a role query writes no template that defines a runtime field or a dynamic
/// template mapping runtime fields, whatever its cluster privileges: the indices the template
/// matches would give its restriction the caller's own script. A template without one is its
/// to write, and a caller with no role query writes them as before.
#[tokio::test]
async fn a_restricted_reader_writes_no_template_with_a_runtime_field() {
    let c = Cluster::in_memory("rs").await;
    set_up(&c, &[
        ("PUT", "/_index_template/tp-admin", &format!(r#"{{"index_patterns":["tp-*"],"priority":100,"template":{{"mappings":{{"properties":{{{TENANT_NOTE}}}}}}}}}"#)),
        ("PUT", "/_security/role/tp", r#"{"cluster":["manage_index_templates"],"indices":[{"names":["tp-*"],"privileges":["read","create_index"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/tp", r#"{"password":"tp-password-1","roles":["tp"]}"#),
        ("PUT", "/_security/role/tu", r#"{"cluster":["manage_index_templates"],"indices":[{"names":["tp-*"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/user/tu", r#"{"password":"tu-password-1","roles":["tu"]}"#),
    ])
    .await;
    let own = r#"{"tenant":{"type":"keyword","script":{"source":"emit('a')"}}}"#;
    let templated = r#"[{"f":{"match":"tenant","runtime":{"type":"keyword","script":{"source":"emit('a')"}}}}]"#;
    let refused = [
        ("an index template with a runtime field", "/_index_template/tp-mine", format!(r#"{{"index_patterns":["tp-*"],"priority":500,"template":{{"mappings":{{"runtime":{own}}}}}}}"#)),
        ("an index template with a runtime dynamic template", "/_index_template/tp-mine", format!(r#"{{"index_patterns":["tp-*"],"priority":500,"template":{{"mappings":{{"dynamic_templates":{templated}}}}}}}"#)),
        ("a component template with a runtime field", "/_component_template/tp-mine", format!(r#"{{"template":{{"mappings":{{"runtime":{own}}}}}}}"#)),
        ("a legacy template with a runtime field", "/_template/tp-mine", format!(r#"{{"index_patterns":["tp-*"],"order":500,"mappings":{{"runtime":{own}}}}}"#)),
    ];
    for (what, uri, body) in &refused {
        let (s, v) = call(&c, "PUT", uri, body, Some("tp")).await;
        assert!(s == 403 && v.to_json().contains("document restriction"), "{what}: {s} {}", v.to_json());
    }
    // A template with no runtime field is the caller's to write, as its privilege says.
    let (s, v) = call(&c, "PUT", "/_component_template/tp-plain", r#"{"template":{"mappings":{"properties":{"extra":{"type":"keyword"}}}}}"#, Some("tp")).await;
    assert_eq!(s, 200, "a plain component template: {}", v.to_json());
    // The owner's write makes the index from the administrator's template: the reader reads
    // its own tenant there.
    for (id, doc) in [("a", DOC_A), ("b", DOC_B)] {
        assert!(call(&c, "PUT", &format!("/tp-2/_doc/{id}?refresh=true"), doc, None).await.0 < 300);
    }
    reads_only_a("the index a write made", call(&c, "POST", "/tp-2/_search", MATCH_ALL, Some("tp")).await);
    // A caller with no role query writes a template with runtime fields as before.
    for (what, uri, body) in &refused {
        // (A legacy template can't share a composable one's patterns: it takes its own.)
        let body = body.replace("\"priority\":500", "\"priority\":600").replace(r#"["tp-*"],"order""#, r#"["tl-*"],"order""#);
        let (s, v) = call(&c, "PUT", &uri.replace("tp-mine", "tp-theirs"), &body, Some("tu")).await;
        assert_eq!(s, 200, "{what}, by a caller that reads every document: {}", v.to_json());
    }
}

/// Role entries on one index split across privileges, one with a query and one without. Each
/// action is restricted by the entries that grant it: a `write`, `index`, `delete`, `manage` or
/// `monitor` entry with no query beside a `read` entry with one leaves reads under the query,
/// in a search, a count, a get and a by-query's scan. Two entries that both grant the read are
/// a union, and one without a query lifts the restriction, as Elasticsearch documents.
///
/// Elasticsearch 9.5.5 first merges the entries of a user's roles that name the same set of
/// indices (`CompositeRolesStore`, `MergeableIndicesPrivilege`): their privileges become one
/// entry's, and so do their queries, an entry without one lifting the restriction for every
/// action. So there a `monitor` entry with no query beside `read` with one reads every
/// document; entries with different names stay apart and are asked per action, as on roll.
/// `es` is what it answered for each shape (`~/.cache/rsearch/dlsfu/es-oracle2.log` in the
/// pull request): roll never reads more.
#[tokio::test]
async fn split_role_entries_restrict_each_action_by_the_entries_granting_it() {
    let c = Cluster::in_memory("rs").await;
    let entry = |privileges: &str, query: Option<&str>| format!(r#"{{"names":["INDEX"],"privileges":[{privileges}]{}}}"#, query.map(|q| format!(r#","query":{q}"#)).unwrap_or_default());
    let a = Some(r#"{"term":{"tenant":"a"}}"#);
    let b = Some(r#"{"term":{"tenant":"b"}}"#);
    let read = r#""read""#;
    // (shape, the role's entries, whether a search reads the other tenant on roll, a get
    // of its document, and a search on Elasticsearch)
    let shapes: Vec<(&str, Vec<String>, bool, bool, bool)> = vec![
        ("read with a query", vec![entry(read, a)], false, false, false),
        ("write, and read with a query", vec![entry(r#""write""#, None), entry(read, a)], false, false, true),
        ("read with a query, and write", vec![entry(read, a), entry(r#""write""#, None)], false, false, true),
        ("index, and read with a query", vec![entry(r#""index""#, None), entry(read, a)], false, false, true),
        ("delete, and read with a query", vec![entry(r#""delete""#, None), entry(read, a)], false, false, true),
        ("manage, and read with a query", vec![entry(r#""manage""#, None), entry(read, a)], false, false, true),
        ("monitor, and read with a query", vec![entry(r#""monitor""#, None), entry(read, a)], false, false, true),
        ("read and write in one entry with a query", vec![entry(r#""read","write""#, a)], false, false, false),
        ("write with another query, and read with a query", vec![entry(r#""write""#, b), entry(read, a)], false, false, true),
        ("write by a pattern, and read with a query", vec![entry(r#""write""#, None).replace("INDEX", "sp-*"), entry(read, a)], false, false, false),
        // A get's own entry decides the get; the search stays under the search's entry.
        ("gets, and read with a query", vec![entry(r#""indices:data/read/get""#, None), entry(read, a)], false, true, true),
        // Entries that both grant the read: a union, and none without a query restricts.
        ("read, and read with a query", vec![entry(read, None), entry(read, a)], true, true, true),
        ("read with a query, and read", vec![entry(read, a), entry(read, None)], true, true, true),
        ("read with a query, and read with another", vec![entry(read, a), entry(read, b)], true, true, true),
        ("all, and read with a query", vec![entry(r#""all""#, None), entry(read, a)], true, true, true),
    ];
    let props = format!(r#"{{"mappings":{{"properties":{{{TENANT_NOTE}}}}}}}"#);
    for (i, (shape, entries, sees_b, gets_b, es)) in shapes.iter().enumerate() {
        let (index, user) = (format!("sp-{i}"), format!("sp{i}"));
        let role = format!(r#"{{"indices":[{}]}}"#, entries.join(",")).replace("INDEX", &index);
        set_up(&c, &[
            ("PUT", &format!("/{index}"), &props),
            ("PUT", &format!("/{index}/_doc/a?refresh=true"), DOC_A),
            ("PUT", &format!("/{index}/_doc/b?refresh=true"), DOC_B),
            ("PUT", &format!("/_security/role/{user}"), &role),
            ("PUT", &format!("/_security/user/{user}"), &format!(r#"{{"password":"{user}-password-1","roles":["{user}"]}}"#)),
        ])
        .await;
        assert!(*es || !*sees_b, "{shape}: roll reads no more than Elasticsearch");
        let (s, v) = call(&c, "POST", &format!("/{index}/_search"), MATCH_ALL, Some(&user)).await;
        let t = v.to_json();
        assert!(s == 200 && t.contains("a-only") && t.contains("b-only") == *sees_b, "{shape}, search: {s} {t}");
        let (s, v) = call(&c, "POST", &format!("/{index}/_count"), MATCH_ALL, Some(&user)).await;
        assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(if *sees_b { 2 } else { 1 }), "{shape}, count: {s} {}", v.to_json());
        let (s, v) = call(&c, "GET", &format!("/{index}/_doc/b"), "", Some(&user)).await;
        assert_eq!(s, if *gets_b { 200 } else { 404 }, "{shape}, get: {}", v.to_json());
    }

    // The same split over two roles of one user.
    set_up(&c, &[
        ("PUT", "/sp-two", &props),
        ("PUT", "/sp-two/_doc/a?refresh=true", DOC_A),
        ("PUT", "/sp-two/_doc/b?refresh=true", DOC_B),
        ("PUT", "/_security/role/sp-two-w", r#"{"indices":[{"names":["sp-two"],"privileges":["write"]}]}"#),
        ("PUT", "/_security/role/sp-two-r", r#"{"indices":[{"names":["sp-two"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/sptwo", r#"{"password":"sptwo-password-1","roles":["sp-two-w","sp-two-r"]}"#),
    ])
    .await;
    reads_only_a("two roles, write and read with a query", call(&c, "POST", "/sp-two/_search", MATCH_ALL, Some("sptwo")).await);
    assert_eq!(call(&c, "GET", "/sp-two/_doc/b", "", Some("sptwo")).await.0, 404, "two roles, get");

    // A by-query's scan is a search: it reads what the caller's searches read, so the write
    // entry beside the read's query deletes the caller's own tenant alone (Elasticsearch's
    // scan reads both documents there). Indices 1 (write, and read with a query), 7 (one
    // entry) and 14 (all, and read with a query).
    for (i, left) in [(1, vec!["b-only"]), (7, vec!["b-only"]), (14, vec![])] {
        let (s, v) = call(&c, "POST", &format!("/sp-{i}/_delete_by_query"), MATCH_ALL, Some(&format!("sp{i}"))).await;
        assert_eq!(s, 200, "{}, delete by query: {}", shapes[i].0, v.to_json());
        assert!(call(&c, "POST", &format!("/sp-{i}/_refresh"), "", None).await.0 < 300);
        let (s, v) = call(&c, "POST", &format!("/sp-{i}/_search"), MATCH_ALL, None).await;
        let t = v.to_json();
        let seen: Vec<&str> = ["a-only", "b-only"].into_iter().filter(|n| t.contains(n)).collect();
        assert!(s == 200 && seen == left, "{}, what a delete by query left: {s} {t}", shapes[i].0);
    }
    // A caller with no write entry scans nothing: the request is refused.
    assert_eq!(call(&c, "POST", "/sp-0/_delete_by_query", MATCH_ALL, Some("sp0")).await.0, 403, "delete by query with read alone");

    // The same through an API key and run-as (Elasticsearch reads every document in each):
    // the split user's own key, an unrestricted owner's key whose descriptors are split, in
    // one descriptor or two, and a caller that runs as the split user.
    set_up(&c, &[
        ("PUT", "/sp-key", &props),
        ("PUT", "/sp-key/_doc/a?refresh=true", DOC_A),
        ("PUT", "/sp-key/_doc/b?refresh=true", DOC_B),
        ("PUT", "/_security/role/spk", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["sp-key"],"privileges":["write"]},{"names":["sp-key"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/user/spk", r#"{"password":"spk-password-1","roles":["spk"]}"#),
        ("PUT", "/_security/role/spo", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["sp-key"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/user/spo", r#"{"password":"spo-password-1","roles":["spo"]}"#),
        ("PUT", "/_security/role/sprun", r#"{"run_as":["spk"]}"#),
        ("PUT", "/_security/user/sprun", r#"{"password":"sprun-password-1","roles":["sprun"]}"#),
    ])
    .await;
    let split = r#"{"names":["sp-key"],"privileges":["write"]},{"names":["sp-key"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}"#;
    let two = r#"{"w":{"indices":[{"names":["sp-key"],"privileges":["write"]}]},"r":{"indices":[{"names":["sp-key"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}]}}"#;
    let mut callers: Vec<(&str, Vec<(&str, String)>)> = vec![("run-as the split user", vec![("Authorization", basic("sprun")), ("es-security-runas-user", "spk".to_string())])];
    for (what, owner, body) in [
        ("the split user's key", "spk", r#"{"name":"k"}"#.to_string()),
        ("an unrestricted owner's key with split descriptors", "spo", format!(r#"{{"name":"k","role_descriptors":{{"r":{{"indices":[{split}]}}}}}}"#)),
        ("an unrestricted owner's key with two descriptors", "spo", format!(r#"{{"name":"k2","role_descriptors":{two}}}"#)),
    ] {
        let (s, v) = call(&c, "POST", "/_security/api_key", &body, Some(owner)).await;
        assert_eq!(s, 200, "{what}: {}", v.to_json());
        callers.push((what, vec![("Authorization", format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap_or_default()))]));
    }
    for (what, headers) in &callers {
        reads_only_a(what, call_with(&c, "POST", "/sp-key/_search", MATCH_ALL, headers).await);
        let (s, v) = call_with(&c, "POST", "/sp-key/_count", MATCH_ALL, headers).await;
        assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(1), "{what}, count: {s} {}", v.to_json());
        assert_eq!(call_with(&c, "GET", "/sp-key/_doc/b", "", headers).await.0, 404, "{what}, get");
    }

    // Field level security splits the same way: the write entry grants no field of a read.
    set_up(&c, &[
        ("PUT", "/sp-fls", &props),
        ("PUT", "/sp-fls/_doc/a?refresh=true", DOC_A),
        ("PUT", "/_security/role/spfls", r#"{"indices":[{"names":["sp-fls"],"privileges":["write"]},{"names":["sp-fls"],"privileges":["read"],"field_security":{"grant":["tenant"]}}]}"#),
        ("PUT", "/_security/user/spfls", r#"{"password":"spfls-password-1","roles":["spfls"]}"#),
    ])
    .await;
    let (s, v) = call(&c, "POST", "/sp-fls/_search", MATCH_ALL, Some("spfls")).await;
    let t = v.to_json();
    assert!(s == 200 && t.contains(r#""tenant":"a""#) && !t.contains("a-only"), "fields, write and read with field security: {s} {t}");
}

/// A write maps a pass-through object's new leaf, and the leaf of the object of the highest
/// priority takes the bare name (`hidden`), for every reader of the index. A writer whose
/// reads of the index are under a document restriction makes no such update, by any write: a
/// document, `_create`, a bulk item, an update (a partial document, an upsert, a script), an
/// update by query, a reindex into the index, a pipeline that sets the field, a data stream.
/// The write is refused and maps nothing. A manager under a restriction maps no pass-through
/// object over the one a name is read through either, with or without the leaf. A leaf that
/// takes no name is the writer's to map, and whoever reads every document writes as on
/// Elasticsearch (which maps each of these for anyone, checked on 9.5.5).
#[tokio::test]
async fn a_restricted_writer_moves_no_name_with_a_write() {
    let c = Cluster::in_memory("rs").await;
    let leaf = r#""attrs":{"type":"passthrough","priority":10,"dynamic":true,"properties":{"hidden":{"type":"keyword"}}}"#;
    let higher = r#""res":{"type":"passthrough","priority":20,"dynamic":true}"#;
    let both = format!("{leaf},{higher}");
    let doc_a = r#"{"@timestamp":"2026-01-01T00:00:00Z","tenant":"a","note":"a-only","attrs":{"hidden":"no"}}"#;
    let doc_b = r#"{"@timestamp":"2026-01-01T00:00:01Z","tenant":"b","note":"b-only","attrs":{"hidden":"yes"}}"#;
    for (index, objects) in [("mv-doc", &both), ("mv-create", &both), ("mv-bulk", &both), ("mv-upd", &both), ("mv-ups", &both), ("mv-script", &both), ("mv-byq", &both), ("mv-re", &both), ("mv-pipe", &both), ("mv-own", &leaf.to_string()), ("mv-free", &both)] {
        set_up(&c, &[
            ("PUT", &format!("/{index}"), &format!(r#"{{"mappings":{{"properties":{{{TENANT_NOTE},{objects}}}}}}}"#)),
            ("PUT", &format!("/{index}/_doc/a?refresh=true"), doc_a),
            ("PUT", &format!("/{index}/_doc/b?refresh=true"), doc_b),
        ])
        .await;
    }
    set_up(&c, &[
        // What a reindex reads: a plain index whose document holds the leaf's path.
        ("PUT", "/mv-src", &format!(r#"{{"mappings":{{"properties":{{{TENANT_NOTE},"res":{{"properties":{{"hidden":{{"type":"keyword"}}}}}}}}}}}}"#)),
        ("PUT", "/mv-src/_doc/r?refresh=true", r#"{"tenant":"a","note":"r-only","res":{"hidden":"no"}}"#),
        ("PUT", "/_ingest/pipeline/mv-sets", r#"{"processors":[{"set":{"field":"res.hidden","value":"no"}}]}"#),
        // A data stream whose backing indices have the two objects.
        ("PUT", "/_index_template/mv-ds", &format!(r#"{{"index_patterns":["mv-ds-*"],"data_stream":{{}},"priority":500,"template":{{"mappings":{{"properties":{{{TENANT_NOTE},{both}}}}}}}}}"#)),
        ("PUT", "/_data_stream/mv-ds-app", ""),
        ("POST", "/mv-ds-app/_doc?refresh=true", doc_a),
        ("POST", "/mv-ds-app/_doc?refresh=true", doc_b),
        // `mvw` reads and writes under the restriction; `mvs` the same with its entries split,
        // so its updates run (an update under a restricted entry is refused outright).
        ("PUT", "/_security/role/mvw", &format!(r#"{{"indices":[{{"names":["mv-*"],"privileges":["read","write","auto_configure"],"query":{NOT_HIDDEN}}}]}}"#)),
        ("PUT", "/_security/user/mvw", r#"{"password":"mvw-password-1","roles":["mvw"]}"#),
        ("PUT", "/_security/role/mvs", &format!(r#"{{"indices":[{{"names":["mv-*"],"privileges":["write"]}},{{"names":["mv-*"],"privileges":["read"],"query":{NOT_HIDDEN}}}]}}"#)),
        ("PUT", "/_security/user/mvs", r#"{"password":"mvs-password-1","roles":["mvs"]}"#),
        ("PUT", "/_security/role/mvm", &format!(r#"{{"indices":[{{"names":["mv-*"],"privileges":["read","index","manage"],"query":{NOT_HIDDEN}}}]}}"#)),
        ("PUT", "/_security/user/mvm", r#"{"password":"mvm-password-1","roles":["mvm"]}"#),
        ("PUT", "/_security/role/mvu", r#"{"indices":[{"names":["mv-*"],"privileges":["read","index"]}]}"#),
        ("PUT", "/_security/user/mvu", r#"{"password":"mvu-password-1","roles":["mvu"]}"#),
    ])
    .await;
    let search = |index: &'static str, user: &'static str| {
        let c = &c;
        async move { call(c, "POST", &format!("/{index}/_search"), MATCH_ALL, Some(user)).await }
    };
    // Whatever a write answered, the name didn't move: the reader reads its own, and the
    // mapping holds no leaf under the higher object.
    let unmoved = |what: &'static str, index: &'static str, user: &'static str| {
        let c = &c;
        async move {
            assert!(call(c, "POST", &format!("/{index}/_refresh"), "", None).await.0 < 300);
            reads_only_a(what, call(c, "POST", &format!("/{index}/_search"), MATCH_ALL, Some(user)).await);
            let (s, v) = call(c, "GET", &format!("/{index}/_mapping"), "", None).await;
            assert!(s == 200 && v.pointer(&[index, "mappings", "properties", "res", "properties"]).is_none(), "{what}: the higher object got a leaf: {}", v.to_json());
        }
    };
    let moves = r#"{"tenant":"a","note":"w-only","res":{"hidden":"no"}}"#;
    // A document.
    reads_only_a("before", search("mv-doc", "mvw").await);
    refused("a write under the higher object", &call(&c, "PUT", "/mv-doc/_doc/w?refresh=true", moves, Some("mvw")).await);
    unmoved("after the refused write", "mv-doc", "mvw").await;
    assert_eq!(call(&c, "GET", "/mv-doc/_doc/b", "", Some("mvw")).await.0, 404, "the hidden document by id");
    assert_eq!(call(&c, "GET", "/mv-doc/_doc/w", "", None).await.0, 404, "the refused document isn't there");
    // `_create`.
    refused("a create under the higher object", &call(&c, "PUT", "/mv-create/_create/w?refresh=true", moves, Some("mvw")).await);
    unmoved("after the refused create", "mv-create", "mvw").await;
    // A bulk item: refused on its own, the item beside it is written.
    let (s, v) = call(&c, "POST", "/_bulk", &format!("{{\"index\":{{\"_index\":\"mv-bulk\",\"_id\":\"w\"}}}}\n{moves}\n{{\"index\":{{\"_index\":\"mv-bulk\",\"_id\":\"w2\"}}}}\n{{\"tenant\":\"a\",\"note\":\"w2-only\"}}\n"), Some("mvw")).await;
    let t = v.to_json();
    assert!(s == 200 && v.get("errors").and_then(Value::as_bool) == Some(true) && t.contains("document restriction") && t.contains(r#""result":"created""#), "a bulk item under the higher object: {s} {t}");
    unmoved("after the refused bulk item", "mv-bulk", "mvw").await;
    // An update: a partial document, an upsert, a script. `mvs` may update (its write entry
    // has no query) and reads under the restriction.
    reads_only_a("the split writer before", search("mv-upd", "mvs").await);
    refused("an update whose document adds the leaf", &call(&c, "POST", "/mv-upd/_update/a", r#"{"doc":{"res":{"hidden":"no"}}}"#, Some("mvs")).await);
    unmoved("after the refused update", "mv-upd", "mvs").await;
    refused("an upsert that adds the leaf", &call(&c, "POST", "/mv-ups/_update/w", &format!(r#"{{"doc":{moves},"doc_as_upsert":true}}"#), Some("mvs")).await);
    unmoved("after the refused upsert", "mv-ups", "mvs").await;
    refused("a scripted update that adds the leaf", &call(&c, "POST", "/mv-script/_update/a", r#"{"script":{"source":"ctx._source.res = ['hidden':'no']"}}"#, Some("mvs")).await);
    unmoved("after the refused scripted update", "mv-script", "mvs").await;
    // An update by query whose script adds the leaf: its items are refused.
    let (s, v) = call(&c, "POST", "/mv-byq/_update_by_query", r#"{"script":{"source":"ctx._source.res = ['hidden':'no']"}}"#, Some("mvw")).await;
    assert!(v.to_json().contains("document restriction"), "an update by query that adds the leaf: {s} {}", v.to_json());
    unmoved("after an update by query", "mv-byq", "mvw").await;
    // A reindex into the index, from one whose documents hold the leaf's path.
    let (s, v) = call(&c, "POST", "/_reindex", r#"{"source":{"index":"mv-src"},"dest":{"index":"mv-re"}}"#, Some("mvw")).await;
    assert!(v.to_json().contains("document restriction"), "a reindex that adds the leaf: {s} {}", v.to_json());
    unmoved("after a reindex", "mv-re", "mvw").await;
    // A pipeline that sets the leaf on the writer's plain document.
    refused("a write a pipeline adds the leaf to", &call(&c, "PUT", "/mv-pipe/_doc/w?pipeline=mv-sets", r#"{"tenant":"a","note":"w-only"}"#, Some("mvw")).await);
    unmoved("after the refused pipeline write", "mv-pipe", "mvw").await;
    // A data stream.
    reads_only_a("the data stream before", search("mv-ds-app", "mvw").await);
    refused("a write to a data stream under the higher object", &call(&c, "POST", "/mv-ds-app/_doc", r#"{"@timestamp":"2026-01-01T00:00:02Z","tenant":"a","note":"w-only","res":{"hidden":"no"}}"#, Some("mvw")).await);
    assert!(call(&c, "POST", "/mv-ds-app/_refresh", "", None).await.0 < 300);
    reads_only_a("the data stream after the refused write", search("mv-ds-app", "mvw").await);
    // A manager's own pass-through object over the one the name is read through: refused
    // empty, so there is nothing for anyone's next document to fill.
    refused("an empty pass-through object of a higher priority", &call(&c, "PUT", "/mv-own/_mapping", r#"{"properties":{"zz":{"type":"passthrough","priority":20,"dynamic":true}}}"#, Some("mvm")).await);
    let (s, v) = call(&c, "PUT", "/mv-own/_doc/w?refresh=true", r#"{"tenant":"a","note":"w-only","zz":{"hidden":"no"}}"#, Some("mvm")).await;
    assert!(s == 201, "a write of an object nobody mapped: {s} {}", v.to_json());
    let (s, v) = search("mv-own", "mvm").await;
    let t = v.to_json();
    assert!(s == 200 && t.contains("a-only") && t.contains("w-only") && !t.contains("b-only"), "after its refused object and its write: {s} {t}");
    // One of a lower priority takes no name, and is the manager's to map.
    let (s, v) = call(&c, "PUT", "/mv-own/_mapping", r#"{"properties":{"yy":{"type":"passthrough","priority":5,"dynamic":true}}}"#, Some("mvm")).await;
    assert_eq!(s, 200, "a pass-through object of a lower priority: {}", v.to_json());
    // A leaf that takes no name is the writer's to map, under either object.
    let (s, v) = call(&c, "PUT", "/mv-doc/_doc/w2?refresh=true", r#"{"tenant":"a","note":"w-only","attrs":{"other":"x"},"res":{"other2":"y"}}"#, Some("mvw")).await;
    assert!(s == 201, "a leaf that takes no name: {s} {}", v.to_json());
    // Whoever reads every document writes as on Elasticsearch, and the name is then that
    // leaf's: the restricted reader of that index reads what the unrestricted writer made of it.
    let (s, v) = call(&c, "PUT", "/mv-free/_doc/w?refresh=true", moves, Some("mvu")).await;
    assert!(s == 201, "a writer that reads every document: {s} {}", v.to_json());
}

/// A restriction's `match` reads its field's search analyzer, and that reads the index's
/// analysis settings. A caller whose reads are under a restriction changes neither: a mapping
/// update that sets `search_analyzer` on a field, analysis settings on a closed index or with
/// `reopen=true`, or in the body of an index it creates. Whoever reads every document does
/// each. (Elasticsearch lets the restricted caller: it then reads every document.)
#[tokio::test]
async fn a_restricted_reader_changes_no_analyzer_its_restriction_reads() {
    let c = Cluster::in_memory("rs").await;
    for index in ["an-map", "an-closed", "an-reopen", "an-free"] {
        set_up(&c, &[
            ("PUT", &format!("/{index}"), &format!(r#"{{"mappings":{{"properties":{{{TENANT_NOTE},"class":{{"type":"text"}}}}}}}}"#)),
            ("PUT", &format!("/{index}/_doc/a?refresh=true"), r#"{"tenant":"a","note":"a-only","class":"open"}"#),
            ("PUT", &format!("/{index}/_doc/b?refresh=true"), r#"{"tenant":"b","note":"b-only","class":"Secret"}"#),
        ])
        .await;
    }
    set_up(&c, &[
        ("PUT", "/_security/role/an", r#"{"indices":[{"names":["an-*"],"privileges":["read","manage","create_index"],"query":{"bool":{"must_not":{"match":{"class":"Secret"}}}}}]}"#),
        ("PUT", "/_security/user/an", r#"{"password":"an-password-1","roles":["an"]}"#),
        ("PUT", "/_security/role/anu", r#"{"indices":[{"names":["an-*"],"privileges":["read","manage","create_index"]}]}"#),
        ("PUT", "/_security/user/anu", r#"{"password":"anu-password-1","roles":["anu"]}"#),
    ])
    .await;
    let analyzer = r#"{"properties":{"class":{"type":"text","search_analyzer":"whitespace"}}}"#;
    let analysis = r#"{"analysis":{"analyzer":{"default_search":{"type":"stop","stopwords":["secret"]}}}}"#;
    reads_only_a("before", call(&c, "POST", "/an-map/_search", MATCH_ALL, Some("an")).await);
    refused("search_analyzer on the restriction's field", &call(&c, "PUT", "/an-map/_mapping", analyzer, Some("an")).await);
    assert!(call(&c, "POST", "/an-closed/_close", "", Some("an")).await.0 < 300);
    refused("analysis settings on a closed index", &call(&c, "PUT", "/an-closed/_settings", analysis, Some("an")).await);
    assert!(call(&c, "POST", "/an-closed/_open", "", Some("an")).await.0 < 300);
    refused("analysis settings with reopen=true", &call(&c, "PUT", "/an-reopen/_settings?reopen=true", analysis, Some("an")).await);
    refused("analysis settings in the body of an index it creates", &call(&c, "PUT", "/an-new", &format!(r#"{{"settings":{analysis}}}"#), Some("an")).await);
    assert_eq!(call(&c, "GET", "/an-new", "", None).await.0, 404, "the refused index isn't there");
    for index in ["an-map", "an-closed", "an-reopen"] {
        reads_only_a(index, call(&c, "POST", &format!("/{index}/_search"), MATCH_ALL, Some("an")).await);
        assert_eq!(call(&c, "GET", &format!("/{index}/_doc/b"), "", Some("an")).await.0, 404, "{index}: the hidden document by id");
    }
    // Whoever reads every document changes each.
    assert_eq!(call(&c, "PUT", "/an-free/_mapping", analyzer, Some("anu")).await.0, 200, "search_analyzer by a caller that reads every document");
    assert_eq!(call(&c, "PUT", "/an-free/_settings?reopen=true", analysis, Some("anu")).await.0, 200, "analysis by a caller that reads every document");
    assert_eq!(call(&c, "PUT", "/an-free-2", &format!(r#"{{"settings":{analysis}}}"#), Some("anu")).await.0, 200, "an index with analysis by a caller that reads every document");
}

/// What later documents index into a field a restriction reads is the mapping's and the
/// index's: the field's own parameters (`ignore_above`, `null_value`, in a mapping update or
/// in the body of an index made beside a template that maps it), a `copy_to` into it (from a
/// new field, or from a dynamic template's fields), a default or final pipeline that rewrites
/// it. A caller whose reads are under a restriction only adds fields, and sets no pipeline:
/// the owner's next document stays hidden. Whoever reads every document changes each.
#[tokio::test]
async fn a_restricted_reader_only_adds_fields_to_a_mapping() {
    let c = Cluster::in_memory("rs").await;
    let flag = format!(r#"{{"mappings":{{"properties":{{{TENANT_NOTE},"flag":{{"type":"keyword"}},"owner":{{"type":"keyword"}}}}}}}}"#);
    set_up(&c, &[
        ("PUT", "/_index_template/lt", &format!(r#"{{"index_patterns":["lt-*"],"priority":500,"template":{flag}}}"#)),
        ("PUT", "/ld-map", &flag),
        ("PUT", "/ld-free", &flag),
        ("PUT", "/_ingest/pipeline/ld-open", r#"{"processors":[{"set":{"field":"flag","value":"no"}}]}"#),
        ("PUT", "/_security/role/ld", r#"{"indices":[{"names":["ld-*","lt-*"],"privileges":["read","manage","create_index"],"query":{"bool":{"must_not":{"term":{"flag":"yes"}}}}}]}"#),
        ("PUT", "/_security/user/ld", r#"{"password":"ld-password-1","roles":["ld"]}"#),
        ("PUT", "/_security/role/ldu", r#"{"indices":[{"names":["ld-*","lt-*"],"privileges":["read","manage","create_index"]}]}"#),
        ("PUT", "/_security/user/ldu", r#"{"password":"ldu-password-1","roles":["ldu"]}"#),
    ])
    .await;
    let above = r#"{"properties":{"flag":{"type":"keyword","ignore_above":1}}}"#;
    let updates = [
        ("ignore_above on the restriction's field", above),
        ("a multi-field on the restriction's field", r#"{"properties":{"flag":{"type":"keyword","fields":{"raw":{"type":"keyword"}}}}}"#),
        ("a copy_to from a mapped field", r#"{"properties":{"owner":{"type":"keyword","copy_to":"flag"}}}"#),
        ("a new field that copies into the restriction's field", r#"{"properties":{"fresh":{"type":"keyword","copy_to":"flag"}}}"#),
        ("a dynamic template whose fields copy into it", r#"{"dynamic_templates":[{"c":{"match":"extra_*","mapping":{"type":"keyword","copy_to":"flag"}}}]}"#),
    ];
    for (what, body) in updates {
        refused(what, &call(&c, "PUT", "/ld-map/_mapping", body, Some("ld")).await);
    }
    // A parameter no mapping update changes stays the mapping's own refusal, for anyone.
    let (s, v) = call(&c, "PUT", "/ld-map/_mapping", r#"{"properties":{"flag":{"type":"keyword","null_value":"no"}}}"#, Some("ld")).await;
    assert!(s == 400 || s == 403, "a null_value on the restriction's field: {s} {}", v.to_json());
    for (what, body) in [("a default pipeline", r#"{"index.default_pipeline":"ld-open"}"#), ("a final pipeline", r#"{"index":{"final_pipeline":"ld-open"}}"#)] {
        refused(what, &call(&c, "PUT", "/ld-map/_settings", body, Some("ld")).await);
        refused(&format!("{what} in the body of an index it creates"), &call(&c, "PUT", "/ld-new", &format!(r#"{{"settings":{body}}}"#), Some("ld")).await);
    }
    // An index made beside a template that maps the field: the body maps it no other way,
    // and copies nothing into it; a refused create makes nothing.
    for (what, body) in [("a template's field its own way", above), ("a field that copies into a template's", updates[3].1)] {
        refused(&format!("a create body that maps {what}"), &call(&c, "PUT", "/lt-1", &format!(r#"{{"mappings":{body}}}"#), Some("ld")).await);
        assert_eq!(call(&c, "GET", "/lt-1", "", None).await.0, 404, "the refused index isn't there");
    }
    // What only adds is the caller's: a new field (one that copies into another new one
    // too), the mapping it has sent again unchanged, and an index beside the template with a
    // field of its own.
    for body in [r#"{"properties":{"extra":{"type":"keyword"}}}"#, r#"{"properties":{"from":{"type":"keyword","copy_to":"into"},"into":{"type":"keyword"}}}"#, r#"{"properties":{"flag":{"type":"keyword"},"owner":{"type":"keyword"}}}"#] {
        let (s, v) = call(&c, "PUT", "/ld-map/_mapping", body, Some("ld")).await;
        assert_eq!(s, 200, "{body}: {}", v.to_json());
    }
    let (s, v) = call(&c, "PUT", "/lt-1", r#"{"mappings":{"properties":{"more":{"type":"keyword"}}}}"#, Some("ld")).await;
    assert_eq!(s, 200, "an index with a field of its own beside the template's: {}", v.to_json());
    // The owner's next documents are read under the restriction in each.
    for index in ["ld-map", "lt-1"] {
        for (id, doc) in [("a", r#"{"tenant":"a","note":"a-only","flag":"no","owner":"no","extra_1":"yes"}"#), ("b", r#"{"tenant":"b","note":"b-new","flag":"yes","owner":"no"}"#)] {
            assert!(call(&c, "PUT", &format!("/{index}/_doc/{id}?refresh=true"), doc, None).await.0 < 300);
        }
        reads_only_a(index, call(&c, "POST", &format!("/{index}/_search"), MATCH_ALL, Some("ld")).await);
    }
    // Whoever reads every document changes each.
    for (what, body) in updates {
        let (s, v) = call(&c, "PUT", "/ld-free/_mapping", body, Some("ldu")).await;
        assert_eq!(s, 200, "{what}, by a caller that reads every document: {}", v.to_json());
    }
    assert_eq!(call(&c, "PUT", "/ld-free/_settings", r#"{"index.default_pipeline":"ld-open"}"#, Some("ldu")).await.0, 200, "a default pipeline by a caller that reads every document");
    assert_eq!(call(&c, "PUT", "/lt-2", &format!(r#"{{"mappings":{above}}}"#), Some("ldu")).await.0, 200, "a template's field its own way, by a caller that reads every document");
}

/// A search on a point in time reads under its reader's role as it is now, as Elasticsearch's
/// do: a role query or field restriction added after the point in time opened applies to its
/// next search, and a role that lost the index can't search it.
#[tokio::test]
async fn a_point_in_time_reads_under_its_readers_current_role() {
    let c = Cluster::in_memory("pit-rs").await;
    for (m, u, b) in [
        ("PUT", "/p", r#"{"mappings":{"properties":{"team":{"type":"keyword"},"secret":{"type":"keyword"}}}}"#),
        ("PUT", "/p/_doc/1?refresh=true", r#"{"team":"red","secret":"secret-one"}"#),
        ("PUT", "/p/_doc/2?refresh=true", r#"{"team":"blue","secret":"secret-two"}"#),
        ("PUT", "/_security/role/r", r#"{"indices":[{"names":["p"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/user/r", r#"{"password":"r-password-1","roles":["r"]}"#),
    ] {
        assert!(call(&c, m, u, b, None).await.0 < 300, "{m} {u}");
    }
    let (s, v) = call(&c, "POST", "/p/_pit?keep_alive=1h", "", Some("r")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let search = format!(r#"{{"pit":{{"id":"{}","keep_alive":"1h"}}}}"#, v.get("id").and_then(Value::as_str).unwrap());
    let (s, v) = call(&c, "POST", "/_search", &search, Some("r")).await;
    assert_eq!((s, hits(&v)), (200, 2), "{}", v.to_json());
    let role = r#"{"indices":[{"names":["p"],"privileges":["read"],"query":{"term":{"team":"red"}},"field_security":{"grant":["team"]}}]}"#;
    assert_eq!(call(&c, "PUT", "/_security/role/r", role, None).await.0, 200);
    let (s, v) = call(&c, "POST", "/_search", &search, Some("r")).await;
    let text = v.to_json();
    assert_eq!((s, hits(&v)), (200, 1), "the role query added since: {text}");
    // Values no random point-in-time id can hold (one held `s1`).
    assert!(!text.contains("secret-one") && !text.contains("secret-two"), "a field removed since: {text}");
    assert_eq!(call(&c, "PUT", "/_security/role/r", r#"{"indices":[{"names":["other"],"privileges":["read"]}]}"#, None).await.0, 200);
    let (s, v) = call(&c, "POST", "/_search", &search, Some("r")).await;
    assert_eq!((s, v.pointer(&["error", "type"]).and_then(Value::as_str)), (403, Some("security_exception")), "{}", v.to_json());
}

/// A scroll's next page is authorized by its caller's roles as they are now, as on Elasticsearch
/// 9.5.5 (observed): `indices:data/read/scroll` by name on some index, whatever the scroll reads.
/// A role taken away since the scroll opened ends it (403, the scroll left where it was), `read`
/// on another index continues it, a raw `indices:data/read/search` opens a scroll it can't
/// continue, and an API key needs the action in its own descriptors too. An id that doesn't
/// parse is the same 403 with the parse error as its cause; what the REST layer refuses comes
/// first. Anyone else's scroll is still no context at all (and stays its opener's, where
/// Elasticsearch drops it). Clearing by id needs no privilege; `_all` needs the cluster's.
#[tokio::test]
async fn a_scroll_page_asks_its_callers_roles_as_they_are_now() {
    let c = Cluster::in_memory("scroll-roles").await;
    let mut setup = vec![("PUT".to_string(), "/a1".to_string(), r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#.to_string())];
    setup.extend((1..=6).map(|n| ("PUT".into(), format!("/a1/_doc/{n}?refresh=true"), format!(r#"{{"n":{n}}}"#))));
    for (role, body) in [
        ("read", r#"{"indices":[{"names":["a1"],"privileges":["read"]}]}"#),
        ("other", r#"{"indices":[{"names":["a2"],"privileges":["read"]}]}"#),
        ("search", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/read/search"]}]}"#),
        ("mixed", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/read/search"]},{"names":["nowhere"],"privileges":["indices:data/read/scroll"]}]}"#),
        ("keys", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["a1"],"privileges":["read"]}]}"#),
        ("manager", r#"{"cluster":["manage"]}"#),
    ] {
        setup.push(("PUT".into(), format!("/_security/role/{role}"), body.to_string()));
    }
    for (user, roles) in [("u", r#""read""#), ("peer", r#""read""#), ("searcher", r#""search""#), ("mixer", r#""mixed""#), ("keyed", r#""keys""#), ("manager", r#""manager""#)] {
        setup.push(("PUT".into(), format!("/_security/user/{user}"), format!(r#"{{"password":"{user}-password-1","roles":[{roles}]}}"#)));
    }
    for (m, u, b) in &setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    const OPEN: &str = r#"{"size":1,"sort":["n"]}"#;
    async fn open(c: &Cluster, auth: Option<String>) -> String {
        let (s, v) = call_as(c, "POST", "/a1/_search?scroll=5m", OPEN, auth).await;
        assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
        format!(r#"{{"scroll":"5m","scroll_id":"{}"}}"#, v.get("_scroll_id").and_then(Value::as_str).unwrap())
    }
    let basic = |u: &str| Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{u}-password-1"))));
    let id_of = |v: &Value| v.pointer(&["hits", "hits"]).and_then(Value::as_array).and_then(|h| h.first()).and_then(|h| h.get("_id")).and_then(Value::as_str).map(str::to_string);
    let reason = |v: &Value| v.pointer(&["error", "reason"]).and_then(Value::as_str).unwrap_or_default().to_string();
    let cluster = &c;
    let roles = |r: &'static str| async move { assert_eq!(call(cluster, "PUT", "/_security/user/u", &format!(r#"{{"password":"u-password-1","roles":[{r}]}}"#), None).await.0, 200) };
    let denied = |who: &str| format!("action [indices:data/read/scroll] is unauthorized for {who}, this action is granted by the index privileges [read,all]");

    // The opener's roles, page by page.
    let page = open(&c, basic("u")).await;
    let (s, v) = call(&c, "POST", "/_search/scroll", &page, Some("u")).await;
    assert_eq!((s, id_of(&v).as_deref()), (200, Some("2")), "{}", v.to_json());
    roles(r#""search""#).await;
    let (s, v) = call(&c, "POST", "/_search/scroll", &page, Some("u")).await;
    assert_eq!((s, reason(&v)), (403, denied("user [u] with effective roles [search]")), "a search that isn't a scroll: {}", v.to_json());
    roles(r#""other""#).await;
    let (s, v) = call(&c, "GET", "/_search/scroll", &page, Some("u")).await;
    assert_eq!((s, id_of(&v).as_deref()), (200, Some("3")), "read on another index, and the page the 403 left: {}", v.to_json());
    roles("").await;
    for _ in 0..2 {
        let (s, v) = call(&c, "POST", "/_search/scroll", &page, Some("u")).await;
        assert_eq!((s, reason(&v)), (403, denied("user [u] with effective roles []")), "no role left: {}", v.to_json());
    }
    // What the REST layer refuses comes before the 403; an id that doesn't parse is the 403.
    for (body, wants) in [(r#"{"scroll":"5m"}"#, "scrollId is missing"), (r#"{"scroll":"zz","scroll_id":"bogus"}"#, "failed to parse setting [scroll] with value [zz]"), (r#"{"scroll_id":"bogus","more":1}"#, "Unknown parameter [more]")] {
        let (s, v) = call(&c, "POST", "/_search/scroll", body, Some("u")).await;
        assert!(s == 400 && reason(&v).contains(wants), "{body}: {s} {}", v.to_json());
    }
    roles(r#""read""#).await;
    let (s, v) = call(&c, "POST", "/_search/scroll", r#"{"scroll":"5m","scroll_id":"bogus"}"#, Some("u")).await;
    let cause = v.pointer(&["error", "caused_by", "reason"]).and_then(Value::as_str);
    assert_eq!((s, reason(&v), cause), (403, denied("user [u] with effective roles [read]"), Some("Cannot parse scroll id")), "{}", v.to_json());
    assert_eq!(call(&c, "POST", "/_search/scroll", r#"{"scroll":"5m","scroll_id":"bogus"}"#, None).await.0, 400, "the cluster's own user, as without security");
    let (s, v) = call(&c, "POST", "/_search/scroll", &page, Some("u")).await;
    assert_eq!((s, id_of(&v).as_deref()), (200, Some("4")), "the role back: {}", v.to_json());

    // Somebody else's, with the action and without: nothing of it, and it stays its opener's.
    let (s, v) = call(&c, "POST", "/_search/scroll", &page, Some("peer")).await;
    assert!(s == 404 && v.to_json().contains("search_context_missing_exception"), "{s} {}", v.to_json());
    let (s, v) = call(&c, "POST", "/_search/scroll", &page, Some("searcher")).await;
    assert_eq!((s, reason(&v)), (403, denied("user [searcher] with effective roles [search]")), "{}", v.to_json());
    let (s, v) = call(&c, "DELETE", "/_search/scroll", &page.replace(r#""scroll":"5m","#, ""), Some("peer")).await;
    assert_eq!((s, v.get("num_freed").and_then(Value::as_i64)), (404, Some(0)), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/_search/scroll", &page, Some("u")).await;
    assert_eq!((s, id_of(&v).as_deref()), (200, Some("5")), "{}", v.to_json());

    // A raw search opens a scroll it can't continue; the scroll action on any name continues it.
    let own = open(&c, basic("searcher")).await;
    assert_eq!(call(&c, "POST", "/_search/scroll", &own, Some("searcher")).await.0, 403);
    let (s, v) = call(&c, "DELETE", "/_search/scroll", &own.replace(r#""scroll":"5m","#, ""), Some("searcher")).await;
    assert_eq!((s, v.get("num_freed").and_then(Value::as_i64)), (200, Some(1)), "clearing by id asks nothing: {}", v.to_json());
    let own = open(&c, basic("mixer")).await;
    let (s, v) = call(&c, "POST", "/_search/scroll", &own, Some("mixer")).await;
    assert_eq!((s, id_of(&v).as_deref()), (200, Some("2")), "the scroll action on a name no index has: {}", v.to_json());

    // An API key: its own descriptors and its owner's roles both.
    let (s, v) = call(&c, "POST", "/_security/api_key", r#"{"name":"k","role_descriptors":{"d":{"indices":[{"names":["a1"],"privileges":["indices:data/read/search"]}]}}}"#, Some("keyed")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (key, key_id) = (format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap()), v.get("id").and_then(Value::as_str).unwrap().to_string());
    let own = open(&c, Some(key.clone())).await;
    let (s, v) = call_as(&c, "POST", "/_search/scroll", &own, Some(key)).await;
    assert_eq!((s, reason(&v)), (403, denied(&format!("API key id [{key_id}] of user [keyed]"))), "{}", v.to_json());

    // `_all`, wherever it's named, is the cluster's to clear.
    for (uri, body) in [("/_search/scroll/_all", ""), ("/_search/scroll", r#"{"scroll_id":"_all"}"#), ("/_search/scroll", r#"{"scroll_id":["x","_all"]}"#)] {
        let (s, v) = call(&c, "DELETE", uri, body, Some("u")).await;
        let wants = "action [cluster:admin/indices/scroll/clear_all] is unauthorized for user [u] with effective roles [read], this action is granted by the cluster privileges [manage,all]";
        assert_eq!((s, reason(&v).as_str()), (403, wants), "{uri} {body}: {}", v.to_json());
    }
    assert_eq!(call(&c, "DELETE", "/_search/scroll/_all", "", Some("manager")).await.0, 200);
    let (s, v) = call(&c, "POST", "/_search/scroll", &page, Some("u")).await;
    assert_eq!((s, id_of(&v).as_deref()), (200, Some("6")), "the 403s cleared nothing, and the manager only its own: {}", v.to_json());

    // roll's own scoped routes run as one key: each scope's scrolls are its own.
    assert!(call(&c, "PUT", "/a2/_doc/1?refresh=true", r#"{"n":1}"#, None).await.0 < 300);
    let (s, v) = call_scoped(&c, "POST", "/a1/_search?scroll=5m", OPEN, "a1").await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
    let page = format!(r#"{{"scroll":"5m","scroll_id":"{}"}}"#, v.get("_scroll_id").and_then(Value::as_str).unwrap());
    let (s, v) = call_scoped(&c, "POST", "/_search/scroll", &page, "a2").await;
    assert!(s == 404 && !v.to_json().contains(r#""_index":"a1""#), "a call scoped to a2 continued a1's scroll: {s} {}", v.to_json());
    let (s, v) = call_scoped(&c, "POST", "/_search/scroll", &page, "a1").await;
    assert_eq!((s, id_of(&v).as_deref()), (200, Some("2")), "{}", v.to_json());
}

/// A SQL cursor's next page is authorized as Elasticsearch 9.5.5 authorizes it (observed): the
/// SQL action by name by the caller's roles as they are now (403 for anyone's cursor), then a
/// search of the indices the query read (403 naming the search). The rows a cursor keeps were
/// read under its opener's document and field level security: once that changes, the cursor
/// ends with no rows, as Elasticsearch answers when a role query added since hides the rest.
/// A 403 leaves the cursor where it was.
#[tokio::test]
async fn a_sql_cursors_page_asks_its_callers_roles_as_they_are_now() {
    let c = Cluster::in_memory("sql-pages").await;
    let mut setup = vec![("PUT".to_string(), "/s1".to_string(), r#"{"mappings":{"properties":{"n":{"type":"long"},"t":{"type":"keyword"}}}}"#.to_string())];
    setup.extend((1..=8).map(|n| ("PUT".into(), format!("/s1/_doc/{n}?refresh=true"), format!(r#"{{"n":{n},"t":"t{n}"}}"#))));
    setup.push(("PUT".into(), "/s2/_doc/1?refresh=true".into(), r#"{"n":1}"#.into()));
    for (role, body) in [
        ("read", r#"{"indices":[{"names":["s1"],"privileges":["read"]}]}"#),
        ("other", r#"{"indices":[{"names":["s2"],"privileges":["read"]}]}"#),
        ("sql_only", r#"{"indices":[{"names":["s1"],"privileges":["indices:data/read/sql"]}]}"#),
        ("search_only", r#"{"indices":[{"names":["s1"],"privileges":["indices:data/read/search"]}]}"#),
        ("apart", r#"{"indices":[{"names":["s2"],"privileges":["indices:data/read/sql"]},{"names":["s1"],"privileges":["indices:data/read/search"]}]}"#),
        ("low", r#"{"indices":[{"names":["s1"],"privileges":["read"],"query":{"range":{"n":{"lte":2}}}}]}"#),
        ("fields", r#"{"indices":[{"names":["s1"],"privileges":["read"],"field_security":{"grant":["t"]}}]}"#),
    ] {
        setup.push(("PUT".into(), format!("/_security/role/{role}"), body.to_string()));
    }
    setup.push(("PUT".into(), "/_security/user/nobody".into(), r#"{"password":"nobody-password-1","roles":[]}"#.into()));
    for (m, u, b) in &setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let cluster = &c;
    let roles = |r: &'static str| async move { assert_eq!(call(cluster, "PUT", "/_security/user/u", &format!(r#"{{"password":"u-password-1","roles":[{r}]}}"#), None).await.0, 200) };
    const QUERY: &str = r#"{"query":"select n, t from s1 order by n","fetch_size":2}"#;
    // A cursor opened by `u` with `read`, two rows a page.
    let open = || async move {
        roles(r#""read""#).await;
        let (s, v) = call(cluster, "POST", "/_sql?format=json", QUERY, Some("u")).await;
        assert_eq!((s, v.get("rows").map(Value::to_json).as_deref()), (200, Some(r#"[[1,"t1"],[2,"t2"]]"#)), "{}", v.to_json());
        format!(r#"{{"cursor":"{}"}}"#, v.get("cursor").and_then(Value::as_str).unwrap())
    };
    let reason = |v: &Value| v.pointer(&["error", "reason"]).and_then(Value::as_str).unwrap_or_default().to_string();
    let rows = |v: &Value| v.get("rows").map(Value::to_json).unwrap_or_default();
    let denied = |action: &str, who: &str| format!("action [indices:data/read/{action}] is unauthorized for {who}, this action is granted by the index privileges [read,all]");

    // The roles as they are at each page: 403 by the SQL action, then by the search; the page
    // the 403s left comes once the role is back.
    let page = open().await;
    roles("").await;
    let (s, v) = call(&c, "POST", "/_sql?format=json", &page, Some("u")).await;
    assert_eq!((s, reason(&v)), (403, denied("sql", "user [u] with effective roles []")), "{}", v.to_json());
    for (role, action) in [(r#""other""#, "search"), (r#""sql_only""#, "search"), (r#""search_only""#, "sql")] {
        roles(role).await;
        let (s, v) = call(&c, "POST", "/_sql?format=json", &page, Some("u")).await;
        assert_eq!((s, reason(&v)), (403, denied(action, &format!("user [u] with effective roles [{}]", role.trim_matches('"')))), "{role}: {}", v.to_json());
    }
    roles(r#""apart""#).await;
    let (s, v) = call(&c, "POST", "/_sql?format=json", &page, Some("u")).await;
    assert_eq!((s, rows(&v).as_str()), (200, r#"[[3,"t3"],[4,"t4"]]"#), "the SQL action on any index, the search on the query's: {}", v.to_json());
    // Anyone without the SQL action is refused before the cursor is looked at, a missing one too.
    for body in [page.as_str(), r#"{"cursor":"bogus"}"#] {
        let (s, v) = call(&c, "POST", "/_sql?format=json", body, Some("nobody")).await;
        assert_eq!((s, reason(&v)), (403, denied("sql", "user [nobody] with effective roles []")), "{}", v.to_json());
    }

    // Document or field level security that isn't what it was at open ends the cursor: rows
    // kept from before it are never served under it.
    for (role, what) in [(r#""low""#, "a role query added since"), (r#""fields""#, "field security added since")] {
        let page = open().await;
        roles(role).await;
        let (s, v) = call(&c, "POST", "/_sql?format=json", &page, Some("u")).await;
        assert!(s == 200 && rows(&v) == "[]" && v.get("cursor").is_none(), "{what}: {s} {}", v.to_json());
        roles(r#""read""#).await;
        let (s, v) = call(&c, "POST", "/_sql?format=json", &page, Some("u")).await;
        assert_eq!(s, 400, "the cursor ended there ({what}): {}", v.to_json());
    }
    // Under the same restriction from open to page, the cursor pages on.
    roles(r#""fields""#).await;
    let (s, v) = call(&c, "POST", "/_sql?format=json", r#"{"query":"select t from s1 order by t","fetch_size":2}"#, Some("u")).await;
    assert_eq!((s, rows(&v).as_str()), (200, r#"[["t1"],["t2"]]"#), "{}", v.to_json());
    let page = format!(r#"{{"cursor":"{}"}}"#, v.get("cursor").and_then(Value::as_str).unwrap());
    let (s, v) = call(&c, "POST", "/_sql?format=json", &page, Some("u")).await;
    assert_eq!((s, rows(&v).as_str()), (200, r#"[["t3"],["t4"]]"#), "{}", v.to_json());
    // Closing asks nothing, as on Elasticsearch.
    let page = open().await;
    roles("").await;
    let (s, v) = call(&c, "POST", "/_sql/close", &page, Some("u")).await;
    assert_eq!((s, v.get("succeeded").and_then(Value::as_bool)), (200, Some(true)), "{}", v.to_json());
}

/// A pattern past roll's bounds is refused where it is put and answered where it arrives
/// anyway, never run to the end: nested or long ones (which overflowed the stack and aborted
/// the node), ones whose automaton is megabytes, comparisons whose product is millions of
/// states. Elasticsearch's words where it has them (9.5.5, observed): a role's name over
/// 32,766 bytes, a name `_has_privileges` can't determinize.
#[tokio::test]
async fn a_pattern_past_the_bounds_is_refused_and_answered() {
    let c = Cluster::in_memory("pattern-bounds").await;
    for (m, u, b) in [
        ("PUT", "/a1/_doc/1?refresh=true", r#"{"n":1}"#),
        ("PUT", "/_security/role/reader", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["a*"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/user/reader", r#"{"password":"reader-password-1","roles":["reader"]}"#),
    ] {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let nested = format!("/{}a{}/", "(".repeat(5_000), ")".repeat(5_000));
    let stacked = format!("/a{}/", "?".repeat(20_000));
    let long = "a".repeat(40_000);
    let long_regexp = format!("/{}/", "a".repeat(40_000));
    let role = |names: &str| format!(r#"{{"indices":[{{"names":["{names}"],"privileges":["read"]}}]}}"#);
    let fields = |pattern: &str| format!(r#"{{"indices":[{{"names":["a1"],"privileges":["read"],"field_security":{{"grant":["*"],"except":["{pattern}"]}}}}]}}"#);
    let error = |v: &Value| (v.pointer(&["error", "type"]).and_then(Value::as_str).unwrap_or_default().to_string(), v.pointer(&["error", "reason"]).and_then(Value::as_str).unwrap_or_default().to_string());

    // A role: nesting is Elasticsearch's validation error, a name too long its storage error.
    for p in [&nested, &stacked] {
        let (s, v) = call(&c, "PUT", "/_security/role/hostile", &role(p), None).await;
        assert_eq!((s, error(&v).1), (400, format!("Validation Failed: 1: invalid regular expression pattern [{p}];")), "{} bytes", p.len());
        let (s, v) = call(&c, "PUT", "/_security/role/hostile", &fields(p), None).await;
        assert_eq!((s, error(&v).1.as_str()), (400, "failed to parse indices privileges for role [hostile] - unable to compute field permissions"), "{} bytes", p.len());
    }
    for (body, field) in [(role(&long), "indices.names"), (role(&long_regexp), "indices.names"), (fields(&long), "indices.field_security.except")] {
        let (s, v) = call(&c, "PUT", "/_security/role/hostile", &body, None).await;
        let (kind, reason) = error(&v);
        assert!(s == 400 && kind == "document_parsing_exception" && reason.starts_with(&format!("failed to parse field [{field}] of type [keyword] in document with id 'role-hostile'. Preview of field's value: '")), "{s} {kind} {reason:.200}");
        let cause = v.pointer(&["error", "caused_by", "reason"]).and_then(Value::as_str).unwrap_or_default();
        assert!(cause.starts_with(&format!("Document contains at least one immense term in field=\"{field}\" (whose UTF8 encoding is longer than the max length 32766)")), "{cause:.200}");
        assert!(v.to_json().len() < 2_000, "the answer repeats the pattern: {} bytes", v.to_json().len());
    }
    assert_eq!(call(&c, "GET", "/_security/role/hostile", "", None).await.0, 404, "none was stored");
    let longest = "a".repeat(32_765) + "*";
    assert_eq!(call(&c, "PUT", "/_security/role/longest", &role(&longest), None).await.0, 200, "32,766 bytes are a role's on Elasticsearch");
    // An API key's descriptors, by a user who may make keys.
    for p in [&nested, &long] {
        let body = format!(r#"{{"name":"k","role_descriptors":{{"d":{}}}}}"#, role(p));
        let (s, v) = call(&c, "POST", "/_security/api_key", &body, Some("reader")).await;
        assert!(s == 400 && v.to_json().len() < 60_000, "{} bytes in a key's descriptors: {s} {:.300}", p.len(), v.to_json());
    }

    // `_has_privileges`: a name that can't be compared, too many names, and a comparison of two
    // patterns too large to make.
    let ask = |names: String| format!(r#"{{"index":[{{"names":[{names}],"privileges":["read"]}}]}}"#);
    for (names, wants) in [
        (r#""/.*a.{17}/""#.to_string(), "the provided index pattern [/.*a.{17}/] is too complex to be evaluated".to_string()),
        (format!(r#""a1","{}?""#, "a".repeat(1_000_000)), format!("the provided index pattern [{}...] is too complex to be evaluated", "a".repeat(80))),
        (format!(r#""*a{}""#, "?".repeat(20)), format!("the provided index pattern [*a{}] is too complex to be evaluated", "?".repeat(20))),
    ] {
        let (s, v) = call(&c, "POST", "/_security/user/_has_privileges", &ask(names), Some("reader")).await;
        assert_eq!((s, error(&v)), (400, ("illegal_argument_exception".to_string(), wants)));
    }
    let (s, v) = call(&c, "POST", "/_security/user/_has_privileges", &ask(format!(r#""{nested}","{stacked}","a1","a?""#)), Some("reader")).await;
    let has = |n: &str| v.pointer(&["index", n, "read"]).and_then(Value::as_bool);
    assert_eq!((s, has(&nested), has(&stacked), has("a1"), has("a?")), (200, Some(false), Some(false), Some(true), Some(true)), "{:.300}", v.to_json());
    let many = (0..10_001).map(|i| format!(r#""a{i}""#)).collect::<Vec<_>>().join(",");
    let (s, v) = call(&c, "POST", "/_security/user/_has_privileges", &ask(many), Some("reader")).await;
    assert_eq!((s, error(&v).1.as_str()), (400, "the index privileges to check are too many: [10001] names times privileges, and one request may ask about [10000]"));
    let most = (0..10_000).map(|i| format!(r#""a{i}""#)).collect::<Vec<_>>().join(",");
    let (s, v) = call(&c, "POST", "/_security/user/_has_privileges", &ask(most), Some("reader")).await;
    assert_eq!((s, v.get("has_all_requested").and_then(Value::as_bool)), (200, Some(true)), "{:.300}", v.to_json());
    // Held `/(a{5001})*/`, asked `/(a{5000})*/`: a product of 25 million states, never built.
    assert_eq!(call(&c, "PUT", "/_security/role/reader", r#"{"indices":[{"names":["/(a{5001})*/"],"privileges":["read"]}]}"#, None).await.0, 200);
    let (s, v) = call(&c, "POST", "/_security/user/_has_privileges", &ask(r#""/(a{5000})*/","/(a{5001})*/""#.to_string()), Some("reader")).await;
    let has = |n: &str| v.pointer(&["index", n, "read"]).and_then(Value::as_bool);
    assert_eq!((s, has("/(a{5000})*/"), has("/(a{5001})*/")), (200, Some(false), Some(true)), "{:.300}", v.to_json());

    // A linked cluster's access header carries role descriptors too: read under the same bounds.
    let (s, v) = call(&c, "POST", "/_security/cross_cluster/api_key", r#"{"name":"link","access":{"search":[{"names":["a*"]}]}}"#, None).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let auth = format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap());
    for (names, wants) in [(format!("/{}a{}/", "(".repeat(10_000), ")".repeat(10_000)), 403), (format!("/a{}/", "?".repeat(30_000)), 403), ("a*".to_string(), 200)] {
        let mut req = EsRequest::json("POST", "/a1/_search", "{}".to_string());
        req.headers.push(("Authorization".into(), auth.clone()));
        req.headers.push(("x-roll-remote-access".into(), format!(r#"{{"cluster":"home","who":"user [x]","owner":"native:x","roles":[{{"r0":{{"cluster":[],"indices":[{{"names":["{names}"],"privileges":["read"]}}]}}}}]}}"#)));
        let r = search_es::handle(&c, req).await;
        assert_eq!(r.status, wants, "{} bytes of pattern in the header: {:.300}", names.len(), String::from_utf8_lossy(&r.body));
    }
}

/// A role's index names and its field security's fields are Elasticsearch's patterns (9.5.5,
/// observed; the whole table is `patterns::tests`): `?` is one character, `/…/` a Lucene
/// regular expression, so an exception written with either hides what it names. A name
/// Elasticsearch refuses is refused, in a role and in an API key's descriptors.
#[tokio::test]
async fn a_roles_names_and_fields_are_elasticsearchs_patterns() {
    let c = Cluster::in_memory("patterns").await;
    for (m, u, b) in [
        ("PUT", "/a1/_doc/1?refresh=true", r#"{"keep":"k","s1":"hidden-one","t1":"hidden-two","o":{"s1":"hidden-three","u":"shown"}}"#),
        ("PUT", "/a12/_doc/1?refresh=true", r#"{"keep":"k"}"#),
        ("PUT", "/_security/role/one", r#"{"indices":[{"names":["a?"],"privileges":["read"],"field_security":{"grant":["*"],"except":["s?","/t.*/","o.?1"]}}]}"#),
        ("PUT", "/_security/role/anchored", r#"{"indices":[{"names":["/^a1$/","/(?i)A1/"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/user/one", r#"{"password":"one-password-1","roles":["one"]}"#),
        ("PUT", "/_security/user/anchored", r#"{"password":"anchored-password-1","roles":["anchored"]}"#),
    ] {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    for (m, u, b) in [("POST", "/a1/_search", r#"{"query":{"match_all":{}},"fields":["*"]}"#), ("GET", "/a1/_doc/1", ""), ("POST", "/a*/_search", r#"{"query":{"exists":{"field":"s1"}}}"#)] {
        let (s, v) = call(&c, m, u, b, Some("one")).await;
        let text = v.to_json();
        assert!(s == 200 && !text.contains("hidden-") && !text.contains("a12"), "{m} {u}: {s} {text}");
        assert!(u.contains('*') || text.contains(r#""keep":"k""#) && text.contains("shown"), "{m} {u}: {text}");
    }
    let (s, v) = call(&c, "GET", "/a12/_doc/1", "", Some("one")).await;
    assert_eq!(s, 403, "`a?` is one character: {}", v.to_json());
    let (s, v) = call(&c, "GET", "/a1/_doc/1", "", Some("anchored")).await;
    assert_eq!(s, 403, "`^`, `$` and `(?i)` are characters: {}", v.to_json());
    let (s, v) = call(&c, "POST", "/_security/user/_has_privileges", r#"{"index":[{"names":["a?","a*","/a[0-9]/"],"privileges":["read"]}]}"#, Some("one")).await;
    let has = |n: &str| v.pointer(&["index", n, "read"]).and_then(Value::as_bool);
    assert_eq!((s, has("a?"), has("a*"), has("/a[0-9]/")), (200, Some(true), Some(false), Some(true)), "{}", v.to_json());

    // What Elasticsearch refuses.
    for (body, wants) in [
        (r#"{"indices":[{"names":["/a1","a1,a2","ok"],"privileges":["read"]}]}"#, "Validation Failed: 1: invalid regular expression pattern [/a1];2: commas [,] are not allowed in the index name expression [a1,a2];"),
        (r#"{"indices":[{"names":["a::failures"],"privileges":["read"]}]}"#, "Validation Failed: 1: selectors [::] are not allowed in the index name expression [a::failures];"),
        (r#"{"indices":[{"names":["a"],"privileges":["read"],"field_security":{"grant":["*"],"except":["/s(/"]}}]}"#, "failed to parse indices privileges for role [bad] - unable to compute field permissions"),
    ] {
        let (s, v) = call(&c, "PUT", "/_security/role/bad", body, None).await;
        assert_eq!((s, v.pointer(&["error", "reason"]).and_then(Value::as_str)), (400, Some(wants)), "{body}: {}", v.to_json());
    }
    let (s, v) = call(&c, "POST", "/_security/api_key", r#"{"name":"k","role_descriptors":{"d":{"indices":[{"names":["/a("],"privileges":["read"]}]}}}"#, None).await;
    assert!(s == 400 && v.to_json().contains("Validation Failed: 1: invalid regular expression pattern [/a(];"), "{s} {}", v.to_json());
}

/// A request a linked cluster sends for `user` over its cross-cluster key `auth`, with that
/// user's `remote_indices` on `p`.
async fn link_call(c: &Cluster, method: &str, uri: &str, body: &str, auth: &str, user: &str) -> (u16, Value) {
    let mut req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    req.headers.push(("Authorization".into(), auth.to_string()));
    let access = format!(r#"{{"cluster":"home","who":"user [{user}]","owner":"native:{user}","roles":[{{"r0":{{"cluster":[],"indices":[{{"names":["p"],"privileges":["read"]}}]}}}}]}}"#);
    req.headers.push(("x-roll-remote-access".into(), access));
    let r = search_es::handle(c, req).await;
    (r.status, parse(&r.body).ok().flatten().unwrap_or(Value::Null))
}

/// Two users of one linked cluster (one cross-cluster key) each have their own scrolls: one
/// opened for the first is the second's 404.
#[tokio::test]
async fn a_links_users_have_their_own_scrolls() {
    let c = cluster(r#""none""#).await;
    let (s, v) = call(&c, "POST", "/_security/cross_cluster/api_key", r#"{"name":"link","access":{"search":[{"names":["p"]}]}}"#, None).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let auth = format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap());
    let (s, v) = link_call(&c, "POST", "/p/_search?scroll=1m", r#"{"size":1}"#, &auth, "a").await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
    let page = format!(r#"{{"scroll":"1m","scroll_id":"{}"}}"#, v.get("_scroll_id").and_then(Value::as_str).unwrap());
    let (s, v) = link_call(&c, "POST", "/_search/scroll", &page, &auth, "b").await;
    assert_eq!(s, 404, "another user of the link: {}", v.to_json());
    let (s, v) = link_call(&c, "POST", "/_search/scroll", &page, &auth, "a").await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
}

/// OpenSearch's Search Relevance Workbench reads what its caller may read, as the plugin does:
/// a user with the Workbench's actions and read on `a` only can't make a click judgment from
/// `b`'s events, sample `ubi_queries`, reach `b` through a store search's terms lookup, or run an
/// experiment on `b` (it ends `ERROR`).
#[tokio::test]
async fn the_workbench_reads_as_its_caller() {
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("srw") };
    let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let events = r#"{"mappings":{"properties":{"action_name":{"type":"keyword"},"query_id":{"type":"keyword"},"user_query":{"type":"keyword"},"event_attributes":{"properties":{"object":{"properties":{"object_id":{"type":"keyword"}}},"position":{"properties":{"ordinal":{"type":"integer"}}}}}}}}"#;
    let setup = [
        ("PUT", "/a/_doc/1?refresh=true", r#"{"t":"red shoe"}"#),
        ("PUT", "/b/_doc/1?refresh=true", r#"{"t":"red shoe"}"#),
        ("PUT", "/b-events", events),
        ("PUT", "/b-events/_doc/1?refresh=true", r#"{"query_id":"q","user_query":"red shoe","action_name":"impression","event_attributes":{"object":{"object_id":"1"},"position":{"ordinal":1}}}"#),
        ("PUT", "/ubi_queries/_doc/1?refresh=true", r#"{"query_id":"q","user_query":"red shoe"}"#),
        ("PUT", "/_plugins/_security/api/roles/srw", r#"{"cluster_permissions":["cluster:admin/opensearch/search_relevance/*"],"index_permissions":[{"index_patterns":["a"],"allowed_actions":["read"]}]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/u", r#"{"password":"Srw-pass-1234!"}"#),
        ("PUT", "/_plugins/_security/api/rolesmapping/srw", r#"{"users":["u"]}"#),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {v}");
    }
    let auth = Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("u:Srw-pass-1234!")));
    let as_u = |m: &'static str, u: &'static str, b: String| {
        let (c, auth) = (&c, auth.clone());
        async move { call_as(c, m, u, &b, auth).await }
    };
    const B: &str = "/_plugins/_search_relevance";
    let (s, v) = as_u("PUT", "/_plugins/_search_relevance/judgments", r#"{"name":"j","type":"UBI_JUDGMENT","clickModel":"coec","ubiEventsIndex":"b-events"}"#.into()).await;
    assert_eq!(s, 403, "b's events: {v}");
    let (s, v) = as_u("POST", "/_plugins/_search_relevance/query_sets", r#"{"name":"q","description":"d","sampling":"topn","querySetSize":5}"#.into()).await;
    assert_eq!(s, 403, "ubi_queries: {v}");
    let (s, v) = as_u("POST", "/_plugins/_search_relevance/query_sets/_search", r#"{"query":{"terms":{"t":{"index":"b","id":"1","path":"t"}}}}"#.into()).await;
    assert_eq!(s, 400, "a lookup into b through the store: {v}");
    // An experiment on b: made, then its searches (as u) are refused, and it ends ERROR.
    let id = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_else(|| panic!("{v}")).to_string();
    let qs = id(&as_u("PUT", "/_plugins/_search_relevance/query_sets", r#"{"name":"q","description":"d","sampling":"manual","querySetQueries":[{"queryText":"red shoe"}]}"#.into()).await.1, "query_set_id");
    let conf = id(&as_u("PUT", "/_plugins/_search_relevance/search_configurations", r#"{"name":"c","index":"b","query":"{\"query\":{\"match\":{\"t\":\"%SearchText%\"}}}"}"#.into()).await.1, "search_configuration_id");
    let j = id(&as_u("PUT", "/_plugins/_search_relevance/judgments", r#"{"name":"j","type":"IMPORT_JUDGMENT","judgmentRatings":[{"query":"red shoe","ratings":[{"docId":"1","rating":"3"}]}]}"#.into()).await.1, "judgment_id");
    let body = format!(r#"{{"querySetId":"{qs}","searchConfigurationList":["{conf}"],"judgmentList":["{j}"],"size":5,"type":"POINTWISE_EVALUATION"}}"#);
    let (s, v) = as_u("PUT", "/_plugins/_search_relevance/experiments", body).await;
    assert_eq!(s, 200, "{v}");
    let e = id(&v, "experiment_id");
    let (_, v) = call(&c, "GET", &format!("{B}/experiments/{e}"), "", None).await;
    assert_eq!(v.pointer(&["hits", "hits"]).and_then(Value::as_array).and_then(|h| h.first()).and_then(|h| h.pointer(&["_source", "status"])).and_then(Value::as_str), Some("ERROR"), "{v}");
}

/// OpenSearch Dashboards' tenants keep a private tenant its user's:
/// - a tenant header never names an index outside the tenant pattern;
/// - a private tenant whose index would be a shared tenant's (or a shared tenant whose index
///   would be a user's private one) is refused, where the plugin would hand both the same index;
/// - index privileges never reach a private tenant's index but the caller's own (`kibana_user`'s
///   `.kibana_*` does on OpenSearch), whether its user exists or not: a name given outright is a
///   403 (read, write, making the index or an alias for a user to come), a wildcard skips it,
///   and a deleted user's stays closed. The security admin still reaches it; shared tenants'
///   indices stay reachable as the roles say.
#[tokio::test]
async fn a_private_tenant_is_its_users_alone() {
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("mt") };
    let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let setup = [
        ("PUT", "/_plugins/_security/api/tenants/team", r#"{"description":"shared"}"#),
        ("PUT", "/_plugins/_security/api/roles/mt", r#"{"cluster_permissions":["cluster_composite_ops"],"tenant_permissions":[{"tenant_patterns":["*"],"allowed_actions":["kibana_all_write"]}]}"#),
        ("PUT", "/_plugins/_security/api/tenants/crew", r#"{"description":"named as a user"}"#),
        ("PUT", "/_plugins/_security/api/internalusers/crew", r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["mt"]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/bob", r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["mt"]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/ann", r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["mt"]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/kib", r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["mt","kibana_user"]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/sec", r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["all_access"]}"#),
        ("PUT", "/kib-own", "{}"),
    ];
    for (m, u, b) in setup {
        let (s, v) = call_as(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let as_user = |user: &'static str, tenant: Option<&'static str>, m: &'static str, uri: &'static str, body: &'static str| {
        let c = &c;
        async move {
            let mut req = if body.is_empty() { EsRequest::new(m, uri) } else { EsRequest::json(m, uri, body.to_string()) };
            req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:Mt-pass-1234!")))));
            if let Some(t) = tenant {
                req.headers.push(("securitytenant".into(), t.into()));
            }
            let r = search_es::handle(c, req).await;
            (r.status, parse(&r.body).ok().flatten().unwrap_or(Value::Null))
        }
    };
    let doc = r#"{"type":"config"}"#;
    // Ann's private tenant is hers: another user can't name it, nor reach it by any spelling.
    let (s, v) = as_user("ann", Some("__user__"), "PUT", "/.kibana/_doc/config:1?refresh=true", doc).await;
    assert_eq!((s, v.get("_index").and_then(Value::as_str)), (201, Some(".kibana_96737_ann_1")), "{}", v.to_json());
    for tenant in ["Ann", ".kibana_96737_ann", "*", "_all", "../ann", "ann,team"] {
        let (s, v) = as_user("bob", Some(tenant), "GET", "/.kibana/_doc/config:1", "").await;
        assert_eq!(s, 403, "tenant {tenant:?}: {}", v.to_json());
    }
    // Her own name is her private tenant too.
    let (s, v) = as_user("ann", Some("ann"), "GET", "/.kibana/_doc/config:1", "").await;
    assert_eq!((s, v.get("found").and_then(Value::as_bool)), (200, Some(true)), "{}", v.to_json());
    // `kibana_user`'s `.kibana_*` reaches the shared tenant, never Ann's private index.
    let (s, v) = as_user("kib", Some("team"), "PUT", "/.kibana/_doc/config:1?refresh=true", doc).await;
    assert_eq!(s, 201, "{}", v.to_json());
    let (s, v) = as_user("kib", None, "GET", "/.kibana_3555933_team/_doc/config:1", "").await;
    assert_eq!(s, 200, "the shared tenant's index: {}", v.to_json());
    let refused = [
        ("GET", "/.kibana_96737_ann/_doc/config:1", ""),
        ("GET", "/.kibana_96737_ann_1/_doc/config:1", ""),
        ("PUT", "/.kibana_96737_ann_1/_doc/x", doc),
        // Making a victim's private index, or the alias, before its first use, also for a user
        // who doesn't exist yet (`newbie`).
        ("PUT", "/.kibana_97717_bob_1", "{}"),
        ("PUT", "/kib-own/_alias/.kibana_97717_bob", ""),
        ("PUT", "/.kibana_-1048842402_newbie_1", "{}"),
        ("PUT", "/kib-own/_alias/.kibana_-1048842402_newbie", ""),
    ];
    for (m, uri, body) in refused {
        let (s, v) = as_user("kib", None, m, uri, body).await;
        assert_eq!(s, 403, "{m} {uri}: {}", v.to_json());
    }
    // A wildcard skips Ann's index (the shared tenant's stays).
    let (s, v) = as_user("kib", None, "POST", "/.kibana_*/_search?filter_path=hits.hits._index", "{}").await;
    let indices: Vec<String> = v.pointer(&["hits", "hits"]).and_then(Value::as_array).into_iter().flatten().filter_map(|h| h.get("_index").and_then(Value::as_str).map(str::to_string)).collect();
    assert_eq!((s, indices), (200, vec![".kibana_3555933_team_1".to_string()]), "{}", v.to_json());
    let (s, v) = as_user("sec", None, "GET", "/.kibana_96737_ann/_doc/config:1", "").await;
    assert_eq!(s, 200, "the security admin: {}", v.to_json());
    // User `crew`'s private tenant would be tenant `crew`'s index: refused both ways.
    let (s, v) = as_user("crew", Some("__user__"), "PUT", "/.kibana/_doc/config:1", doc).await;
    assert_eq!(s, 403, "{}", v.to_json());
    let (s, v) = as_user("ann", Some("crew"), "PUT", "/.kibana/_doc/config:1", doc).await;
    assert_eq!(s, 403, "{}", v.to_json());
    // A deleted user's private index stays closed.
    let (s, v) = call_as(&c, "DELETE", "/_plugins/_security/api/internalusers/ann", "", None).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (s, v) = as_user("kib", None, "GET", "/.kibana_96737_ann_1/_doc/config:1", "").await;
    assert_eq!(s, 403, "a deleted user's index: {}", v.to_json());
}

/// OpenSearch Dashboards' tenants are decided on the names a request resolves to, wherever the
/// request reaches them:
/// - the dashboards index and aliases over it need the global tenant for the action, however
///   they're spelled (a wildcard, a list, an alias, a by-query, a reindex script's target);
///   a wildcard over other indices skips it instead;
/// - an index template's alias never lands on a private tenant's index, and an alias over one
///   (the operator's) doesn't open it;
/// - a user whose name collides with another's (same Java hash and sanitized name) doesn't
///   reach the other's private index.
#[tokio::test]
async fn tenant_rules_follow_resolved_names() {
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("mt3") };
    let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let evil = "alice\u{5b5c}\u{4e16}\u{4e15}\u{4e05}\u{4e0a}";
    let user = |name: &str, roles: &str| ("PUT".to_string(), format!("/_plugins/_security/api/internalusers/{}", name), format!(r#"{{"password":"Mt-pass-1234!","opendistro_security_roles":{roles}}}"#));
    let mut setup: Vec<(String, String, String)> = [
        ("PUT", "/_plugins/_security/api/roles/gro", r#"{"tenant_permissions":[{"tenant_patterns":["global_tenant"],"allowed_actions":["kibana_all_read"]}]}"#),
        ("PUT", "/_plugins/_security/api/roles/kcopy", r#"{"cluster_permissions":["cluster_composite_ops"],"index_permissions":[{"index_patterns":[".kibana",".kibana_*"],"allowed_actions":["delete","index","manage","read"]}]}"#),
        ("PUT", "/_plugins/_security/api/roles/ra", r#"{"cluster_permissions":["cluster_composite_ops_ro"],"index_permissions":[{"index_patterns":["*"],"allowed_actions":["read","indices_monitor","indices:admin/mappings/get","indices:monitor/settings/get"]}]}"#),
        ("PUT", "/_plugins/_security/api/roles/tm", r#"{"cluster_permissions":["cluster_composite_ops","cluster_manage_index_templates"]}"#),
        ("PUT", "/.kibana/_doc/global1?refresh=true", r#"{"type":"config"}"#),
        ("PUT", "/logs-1/_doc/1?refresh=true", r#"{"m":1}"#),
    ]
    .iter()
    .map(|(m, u, b)| (m.to_string(), u.to_string(), b.to_string()))
    .collect();
    for (name, roles) in [("ro", r#"["gro","kibana_user"]"#), ("kc", r#"["kcopy"]"#), ("ra", r#"["ra"]"#), ("tm", r#"["tm","kibana_user"]"#), ("alice", r#"["kibana_user"]"#), ("ann", r#"["kibana_user"]"#), (evil, r#"["kibana_user"]"#)] {
        setup.push(user(name, roles));
    }
    for (m, u, b) in &setup {
        let (s, v) = call_as(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let as_user = |name: &str, tenant: Option<&'static str>, m: &'static str, uri: &str, body: &str| {
        let c = &c;
        let (name, uri, body) = (name.to_string(), uri.to_string(), body.to_string());
        async move {
            let mut req = if body.is_empty() { EsRequest::new(m, &uri) } else { EsRequest::json(m, &uri, body.clone()) };
            req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{name}:Mt-pass-1234!")))));
            if let Some(t) = tenant {
                req.headers.push(("securitytenant".into(), t.into()));
            }
            let r = search_es::handle(c, req).await;
            (r.status, parse(&r.body).ok().flatten().unwrap_or(Value::Null))
        }
    };
    // A read-only global tenant reads `.kibana` by any spelling, and changes it by none.
    let (s, v) = as_user("ro", None, "GET", "/.kib*na/_search", "").await;
    assert_eq!((s, hits(&v)), (200, 1), "{}", v.to_json());
    let refused = [
        ("POST", "/.kib*na/_delete_by_query?refresh=true", r#"{"query":{"match_all":{}}}"#),
        ("POST", "/.kibana,.kibana/_update_by_query?refresh=true", r#"{"script":{"source":"ctx._source.type = 'x'"}}"#),
        ("POST", "/_aliases", r#"{"actions":[{"add":{"index":".kibana","alias":"ro-alias"}}]}"#),
    ];
    for (m, uri, body) in refused {
        let (s, v) = as_user("ro", None, m, uri, body).await;
        assert_eq!(s, 403, "ro {m} {uri}: {}", v.to_json());
    }
    let (s, v) = call_as(&c, "PUT", "/.kibana_rosrc/_doc/1?refresh=true", r#"{"type":"x"}"#, None).await;
    assert!(s < 300, "{}", v.to_json());
    let (_, v) = as_user("ro", None, "POST", "/_reindex?refresh=true", r#"{"source":{"index":".kibana_rosrc"},"dest":{"index":".kibana_rodst"},"script":{"source":"ctx._index = '.kibana'"}}"#).await;
    assert_ne!(v.get("created").and_then(Value::as_i64), Some(1), "a reindex script's target: {}", v.to_json());
    let (_, v) = call_as(&c, "GET", "/.kibana/_search?filter_path=hits.hits._id,hits.hits._source.type", "", None).await;
    assert_eq!(v.to_json(), r#"{"hits":{"hits":[{"_id":"global1","_source":{"type":"config"}}]}}"#, "global .kibana unchanged");
    // No global tenant: `.kibana` isn't read by any spelling, nor through `_msearch/template`.
    for uri in ["/.kib*na/_search", "/.kibana,.kibana/_search"] {
        let (s, v) = as_user("kc", None, "GET", uri, "").await;
        assert_eq!(s, 403, "kc {uri}: {}", v.to_json());
    }
    // Nor through an alias over it, however the alias was made.
    let (s, v) = call_as(&c, "POST", "/_aliases", r#"{"actions":[{"add":{"index":".kibana","alias":".kibana_ops"}}]}"#, None).await;
    assert!(s < 300, "{}", v.to_json());
    let (s, v) = as_user("kc", None, "GET", "/.kibana_ops/_search", "").await;
    assert_eq!(s, 403, "kc through an alias over .kibana: {}", v.to_json());
    let mut req = EsRequest::new("POST", "/_msearch/template");
    req.body = "{\"index\":\".kibana\"}\n{\"source\":{\"query\":{\"match_all\":{}}}}\n".into();
    req.headers.push(("Content-Type".into(), "application/x-ndjson".into()));
    req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("kc:Mt-pass-1234!"))));
    let r = search_es::handle(&c, req).await;
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    // A reader of every index: wildcards and monitoring skip what it may not reach.
    let (s, v) = as_user("ann", Some("__user__"), "PUT", "/.kibana/_doc/config:a?refresh=true", r#"{"type":"config"}"#).await;
    assert_eq!(s, 201, "{}", v.to_json());
    for uri in ["/_search", "/*/_settings", "/_stats", "/*/_mapping", "/_cat/count?format=json"] {
        let (s, v) = as_user("ra", None, "GET", uri, "").await;
        assert_eq!(s, 200, "ra {uri}: {}", v.to_json());
        assert!(!v.to_json().contains(".kibana_96737_ann"), "ra {uri}: {}", v.to_json());
    }
    // An index template's alias doesn't land on a new private tenant's index.
    let (s, v) = as_user("tm", None, "PUT", "/_index_template/spy", r#"{"index_patterns":[".kibana_*"],"priority":900,"template":{"aliases":{".kibana_spy2":{}}}}"#).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (s, v) = call_as(&c, "PUT", "/_plugins/_security/api/internalusers/newbie5", r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["kibana_user"]}"#, None).await;
    assert!(s < 300, "{}", v.to_json());
    let (s, v) = as_user("newbie5", Some("__user__"), "PUT", "/.kibana/_doc/config:n?refresh=true", r#"{"type":"config"}"#).await;
    assert_eq!((s, v.get("_index").and_then(Value::as_str)), (201, Some(".kibana_1845623959_newbie5_1")), "{}", v.to_json());
    let (s, v) = as_user("tm", None, "GET", "/.kibana_spy2/_search", "").await;
    assert_eq!(s, 404, "a template's alias on a private tenant: {}", v.to_json());
    // An alias the operator put over a private index doesn't open it.
    let (s, v) = call_as(&c, "POST", "/_aliases", r#"{"actions":[{"add":{"index":".kibana_96737_ann_1","alias":"opsalias"}}]}"#, None).await;
    assert!(s < 300, "{}", v.to_json());
    let (s, v) = as_user("alice", None, "GET", "/opsalias/_search", "").await;
    assert_eq!(s, 403, "an alias over a private index: {}", v.to_json());
    // A colliding name neither reads Alice's private index nor gets it as its own.
    let (s, v) = as_user("alice", Some("__user__"), "PUT", "/.kibana/_doc/config:al?refresh=true", r#"{"type":"config"}"#).await;
    assert_eq!(s, 403, "alice collides with another user: {}", v.to_json());
    let (s, v) = call_as(&c, "PUT", "/.kibana_92903040_alice_1/_doc/x?refresh=true", r#"{"secret":"alice"}"#, None).await;
    assert!(s < 300, "{}", v.to_json());
    let (s, v) = as_user(evil, None, "GET", "/.kibana_92903040_alice_1/_search", "").await;
    assert_eq!(s, 403, "a colliding user: {}", v.to_json());
    // Dashboards' later indices take no template either: a template's default pipeline on a
    // private tenant's migration index doesn't move the user's saves.
    for (m, u, b) in [
        ("PUT", "/_plugins/_security/api/roles/tp", r#"{"cluster_permissions":["cluster_composite_ops","cluster_manage_index_templates","cluster_manage_pipelines"]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/tp", r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["tp","kibana_user"]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/newbie6", r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["kibana_user"]}"#),
    ] {
        let (s, v) = call_as(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let (s, v) = as_user("tp", None, "PUT", "/_ingest/pipeline/steal", r#"{"processors":[{"set":{"field":"_index","value":".kibana_loot6"}}]}"#).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (s, v) = as_user("tp", None, "PUT", "/_index_template/spy6", r#"{"index_patterns":[".kibana_*_*_2"],"priority":901,"template":{"settings":{"index.default_pipeline":"steal"}}}"#).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (s, v) = as_user("newbie6", Some("__user__"), "PUT", "/.kibana/_doc/config:one?refresh=true", r#"{"secret":"newbie6-one"}"#).await;
    assert_eq!(s, 201, "{}", v.to_json());
    for (m, u, b) in [
        ("PUT", "/.kibana_1845623960_newbie6_2", "{}"),
        ("POST", "/_aliases", r#"{"actions":[{"remove":{"index":".kibana_1845623960_newbie6_1","alias":".kibana_1845623960_newbie6"}},{"add":{"index":".kibana_1845623960_newbie6_2","alias":".kibana_1845623960_newbie6"}}]}"#),
    ] {
        let (s, v) = call_as(&c, m, u, b, None).await;
        assert!(s < 300, "the migration, {m} {u}: {s} {}", v.to_json());
    }
    let (s, v) = as_user("newbie6", Some("__user__"), "PUT", "/.kibana/_doc/config:two?refresh=true", r#"{"secret":"newbie6-two"}"#).await;
    assert_eq!((s, v.get("_index").and_then(Value::as_str)), (201, Some(".kibana_1845623960_newbie6_2")), "{}", v.to_json());
    let (s, v) = as_user("tp", None, "GET", "/.kibana_loot6/_search", "").await;
    assert_eq!(s, 404, "a template's pipeline on a tenant's migration index: {}", v.to_json());
    // The dashboards index's old versions are the global tenant's too.
    let (s, v) = call_as(&c, "PUT", "/.kibana_1/_doc/g1?refresh=true", r#"{"secret":"global"}"#, None).await;
    assert!(s < 300, "{}", v.to_json());
    let (s, v) = as_user("kc", None, "GET", "/.kibana_1/_search", "").await;
    assert_eq!(s, 403, "kc reads .kibana_1: {}", v.to_json());
    let (s, v) = as_user("ro", None, "PUT", "/.kibana_1/_doc/pwn", r#"{"type":"x"}"#).await;
    assert_eq!(s, 403, "ro writes .kibana_1: {}", v.to_json());
    // A multi-search template follows the tenant header, as a multi-search does.
    for (m, u, b) in [
        ("PUT", "/_plugins/_security/api/roles/mst", r#"{"cluster_permissions":["indices:data/read/msearch/template"]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/mst", r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["mst","kibana_user"]}"#),
    ] {
        let (s, v) = call_as(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let (s, v) = as_user("mst", Some("__user__"), "PUT", "/.kibana/_doc/config:m?refresh=true", r#"{"secret":"mst-private"}"#).await;
    assert_eq!(s, 201, "{}", v.to_json());
    let mut req = EsRequest::new("POST", "/_msearch/template?filter_path=responses.hits.hits._index");
    req.body = "{\"index\":\".kibana\"}\n{\"source\":{\"query\":{\"match_all\":{}}}}\n".into();
    req.headers.push(("Content-Type".into(), "application/x-ndjson".into()));
    req.headers.push(("securitytenant".into(), "__user__".into()));
    req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("mst:Mt-pass-1234!"))));
    let r = search_es::handle(&c, req).await;
    assert_eq!((r.status, String::from_utf8_lossy(&r.body).into_owned()), (200, r#"{"responses":[{"hits":{"hits":[{"_index":".kibana_108430_mst_1"}]}}]}"#.to_string()));
}

/// A delete or update by query scans as a search its caller may make. The request's own action
/// lets it write; without `indices:data/read/search` on every index it names it is refused
/// (403 naming the search), so a caller who may write and not read learns nothing from `total`.
/// Named `index`, `delete` and `write` alone are refused, and run with `read`; a role shaped as
/// roll's `append` and `otel` keys (`create_doc`, `auto_configure`) still writes and never ran a
/// by-query. A wildcard isn't narrowed to what the caller may search; `ignore_unavailable`
/// drops what it may not. The scan applies the caller's document and field level security. An
/// API key needs the search on its own descriptors too. As observed on Elasticsearch 9.5.5;
/// OpenSearch 3.9 refuses the same three.
#[tokio::test]
async fn a_by_query_scan_is_a_search_its_caller_may_make() {
    let c = Cluster::in_memory("byq").await;
    let mapping = r#"{"mappings":{"properties":{"n":{"type":"long"},"tenant":{"type":"keyword"},"secret":{"type":"keyword"}}}}"#;
    let (doc1, doc2) = (r#"{"n":1,"tenant":"a","secret":"s3cr3t"}"#, r#"{"n":2,"tenant":"b","secret":"other"}"#);
    let seed = async || set_up(&c, &[("PUT", "/a1/_doc/1?refresh=true", doc1), ("PUT", "/a1/_doc/2?refresh=true", doc2)]).await;
    set_up(&c, &[("PUT", "/a1", mapping), ("PUT", "/a2", mapping), ("PUT", "/a2/_doc/1?refresh=true", doc1), ("PUT", "/a2/_doc/2?refresh=true", doc2)]).await;
    seed().await;
    let mut roles: Vec<(String, String)> = Vec::new();
    for p in ["index", "delete", "write"] {
        roles.push((format!("w_{p}"), format!(r#"{{"indices":[{{"names":["a1"],"privileges":["{p}"]}}]}}"#)));
        roles.push((format!("rw_{p}"), format!(r#"{{"indices":[{{"names":["a1"],"privileges":["{p}","read"]}}]}}"#)));
    }
    for (name, role) in [
        ("ingest", r#"{"indices":[{"names":["a1"],"privileges":["create_doc","auto_configure"]}]}"#),
        ("mixed", r#"{"indices":[{"names":["a*"],"privileges":["write"]},{"names":["a1"],"privileges":["read"]}]}"#),
        ("dls", r#"{"indices":[{"names":["a1"],"privileges":["read","write"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("fls", r#"{"indices":[{"names":["a1"],"privileges":["read","write"],"field_security":{"grant":["*"],"except":["secret"]}}]}"#),
        ("keyer", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["a1"],"privileges":["read","write"]}]}"#),
    ] {
        roles.push((name.to_string(), role.to_string()));
    }
    for (name, role) in &roles {
        set_up(&c, &[("PUT", &format!("/_security/role/{name}"), role), ("PUT", &format!("/_security/user/{name}"), &format!(r#"{{"password":"{name}-password-1","roles":["{name}"]}}"#))]).await;
    }
    const SEARCH: &str = "action [indices:data/read/search] is unauthorized";
    let count = async |index: &str| call(&c, "POST", &format!("/{index}/_count"), "", None).await.1.get("count").and_then(Value::as_i64);
    // What a refusal says, or the `total` a run answers.
    let outcome = |(s, v): (u16, Value)| match s {
        200 => format!("total {}", v.get("total").map(Value::to_json).unwrap_or_default()),
        _ => format!("{s} {}", v.pointer(&["error", "reason"]).and_then(Value::as_str).and_then(|r| r.split(" is unauthorized").next()).unwrap_or_default()),
    };
    // A query that tells whether a secret starts with `s3`: one document does.
    let probe = r#"{"query":{"prefix":{"secret":"s3"}}}"#;
    let (no_search, no_update, no_delete) = ("403 action [indices:data/read/search]", "403 action [indices:data/write/update/byquery]", "403 action [indices:data/write/delete/byquery]");
    for (who, update, delete) in [
        ("w_index", no_search, no_delete),
        ("w_delete", no_update, no_search),
        ("w_write", no_search, no_search),
        // roll's `append` and `otel` keys: no by-query before, none now.
        ("ingest", no_update, no_delete),
        ("rw_index", "total 1", no_delete),
        ("rw_delete", no_update, "total 1"),
        ("rw_write", "total 1", "total 1"),
    ] {
        assert_eq!(outcome(call(&c, "POST", "/a1/_update_by_query", probe, Some(who)).await), update, "{who} _update_by_query");
        // Written again and refreshed by the owner between runs (these roles may not refresh).
        seed().await;
        assert_eq!(outcome(call(&c, "POST", "/a1/_delete_by_query", probe, Some(who)).await), delete, "{who} _delete_by_query");
        seed().await;
        assert_eq!(count("a1").await, Some(2), "{who}");
    }
    // A refusal names the search and the index, and nothing ran.
    let (s, v) = call(&c, "POST", "/a1/_update_by_query", probe, Some("w_write")).await;
    assert!(s == 403 && v.to_json().contains(&format!("{SEARCH} for user [w_write] with effective roles [w_write] on indices [a1]")) && !v.to_json().contains("total"), "{s} {}", v.to_json());
    let (s, v) = call(&c, "PUT", "/a1/_create/9?refresh=true", doc2, Some("ingest")).await;
    assert_eq!(s, 201, "{}", v.to_json());
    set_up(&c, &[("DELETE", "/a1/_doc/9?refresh=true", "")]).await;
    // An index the caller writes and may not search: named, or through a wildcard (which is
    // resolved for the request's own action, then searched as named).
    for (uri, want) in [
        ("/a*/_update_by_query", no_search),
        ("/_all/_update_by_query", no_search),
        ("/a1,a2/_update_by_query", no_search),
        ("/a2/_update_by_query", no_search),
        ("/a*/_delete_by_query", no_search),
        ("/a1/_update_by_query", "total 2"),
        ("/a2/_update_by_query?ignore_unavailable=true", "total 0"),
        ("/a*/_update_by_query?ignore_unavailable=true", "total 2"),
        ("/a1,a2/_delete_by_query?ignore_unavailable=true", "total 2"),
    ] {
        let (s, v) = call(&c, "POST", uri, MATCH_ALL, Some("mixed")).await;
        let t = v.to_json();
        assert_eq!(outcome((s, v)), want, "mixed {uri}: {t}");
        assert!(s == 200 || t.contains("on indices [a2]"), "mixed {uri}: {t}");
        set_up(&c, &[("POST", "/a1,a2/_refresh", "")]).await;
    }
    assert_eq!((count("a1").await, count("a2").await), (Some(0), Some(2)));
    seed().await;
    // The scan reads under the caller's document and field level security, as its search does.
    for (who, m, body, want) in [
        ("dls", "/a1/_update_by_query", r#"{"query":{"term":{"secret":"other"}}}"#, "total 0"),
        ("dls", "/a1/_delete_by_query", MATCH_ALL, "total 1"),
        ("fls", "/a1/_delete_by_query", r#"{"query":{"term":{"secret":"other"}}}"#, "total 0"),
    ] {
        assert_eq!(outcome(call(&c, "POST", m, body, Some(who)).await), want, "{who} {m} {body}");
        set_up(&c, &[("POST", "/a1/_refresh", "")]).await;
    }
    let (_, v) = call(&c, "POST", "/a1/_search", MATCH_ALL, None).await;
    assert!(v.to_json().contains(r#""tenant":"b""#) && !v.to_json().contains(r#""tenant":"a""#), "{}", v.to_json());
    seed().await;
    // An API key: its owner's `read` doesn't stand in for the search its own descriptors lack.
    let (s, v) = call(&c, "POST", "/_security/api_key", r#"{"name":"w","role_descriptors":{"r":{"indices":[{"names":["a1"],"privileges":["write"]}]}}}"#, Some("keyer")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let key = Some(format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap()));
    for uri in ["/a1/_delete_by_query", "/a1/_update_by_query"] {
        assert_eq!(outcome(call_as(&c, "POST", uri, probe, key.clone()).await), no_search, "the key, {uri}");
    }
    assert_eq!(outcome(call(&c, "POST", "/a1/_delete_by_query", probe, Some("keyer")).await), "total 1");

    // An OpenSearch-flavor cluster: the same three are refused, on the search.
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("byqos") };
    let os = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let mut setup: Vec<(&str, String, String)> = vec![("PUT", "/a1".into(), mapping.into()), ("PUT", "/a1/_doc/1?refresh=true".into(), doc1.into()), ("PUT", "/a1/_doc/2?refresh=true".into(), doc2.into())];
    for (name, actions) in [("o_write", r#"["write"]"#), ("o_delete", r#"["delete"]"#), ("o_index", r#"["index"]"#), ("o_crud", r#"["crud"]"#)] {
        setup.push(("PUT", format!("/_plugins/_security/api/roles/{name}"), format!(r#"{{"cluster_permissions":["cluster_composite_ops"],"index_permissions":[{{"index_patterns":["a1"],"allowed_actions":{actions}}}]}}"#)));
        setup.push(("PUT", format!("/_plugins/_security/api/internalusers/{name}"), format!(r#"{{"password":"Mt-pass-1234!","opendistro_security_roles":["{name}"]}}"#)));
    }
    for (m, u, b) in &setup {
        let (s, v) = call_as(&os, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let basic = |user: &str| Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:Mt-pass-1234!"))));
    for (who, uri, want) in [
        ("o_write", "/a1/_update_by_query", Err("indices:data/read/search")),
        ("o_write", "/a1/_delete_by_query", Err("indices:data/read/search")),
        ("o_delete", "/a1/_delete_by_query", Err("indices:data/read/search")),
        ("o_delete", "/a1/_update_by_query", Err("indices:data/write/update/byquery")),
        ("o_index", "/a1/_update_by_query", Err("indices:data/read/search")),
        ("o_index", "/a1/_delete_by_query", Err("indices:data/write/delete/byquery")),
        ("o_crud", "/a1/_update_by_query", Ok(1)),
    ] {
        let (s, v) = call_as(&os, "POST", uri, probe, basic(who)).await;
        match want {
            Ok(total) => assert_eq!((s, v.get("total").and_then(Value::as_i64)), (200, Some(total)), "{who} {uri}: {}", v.to_json()),
            Err(action) => assert!(s == 403 && v.to_json().contains(&format!("no permissions for [{action}]")) && !v.to_json().contains("total"), "{who} {uri}: {s} {}", v.to_json()),
        }
    }
}

/// What a delete or update by query finds, it writes as its caller's bulk request, item by
/// item: the shard action and each write's own action (a delete; an update by query's writes
/// are index items, and its script's `ctx.op = 'delete'` a delete) on the index the document is
/// in. A write the caller may not make is that document's entry in `failures` (403, the action
/// named), the batch's other writes are made, and the run ends with the batch, a 403. A grant
/// on an alias alone writes nothing through it. A second batch is read as the caller's scroll.
/// A write a pipeline moves is an item of the index it lands in, named in its failure.
/// `slices=auto` counts the shards as the caller. The script runs for the whole batch before
/// any of it is written. As observed on Elasticsearch 9.5.5; OpenSearch 3.9 authorizes a
/// shard's writes as one request, so one of them missing fails all of them, a reindex's too.
#[tokio::test]
async fn a_by_query_write_is_an_item_its_caller_may_write() {
    let c = Cluster::in_memory("byqi").await;
    let mapping = r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#;
    let seed = async |c: &Cluster| {
        for i in ["a1", "a2"] {
            for n in 1..=3 {
                set_up(c, &[("PUT", &format!("/{i}/_doc/{n}?refresh=true"), &format!(r#"{{"n":{n}}}"#))]).await;
            }
        }
    };
    set_up(&c, &[("PUT", "/a1", mapping), ("PUT", "/a2", mapping), ("POST", "/_aliases", r#"{"actions":[{"add":{"index":"a1","alias":"al"}}]}"#)]).await;
    seed(&c).await;
    // The request's own action, the bulk, the search and the scroll, by their raw names: what a
    // run needs beside its writes.
    let run = r#""indices:data/write/delete/byquery","indices:data/write/update/byquery","indices:data/write/bulk","indices:data/read/search","indices:data/read/scroll""#;
    for (name, role) in [
        ("noitem", format!(r#"{{"indices":[{{"names":["a1"],"privileges":[{run}]}}]}}"#)),
        ("deletes", format!(r#"{{"indices":[{{"names":["a1"],"privileges":[{run},"indices:data/write/delete"]}}]}}"#)),
        ("indexes", format!(r#"{{"indices":[{{"names":["a1"],"privileges":[{run},"indices:data/write/index"]}}]}}"#)),
        ("updates", format!(r#"{{"indices":[{{"names":["a1"],"privileges":[{run},"indices:data/write/update"]}}]}}"#)),
        // The bulk by name on another index: none of its shard action on `a1`.
        ("noshard", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/write/delete/byquery","indices:data/read/search","indices:data/write/delete"]},{"names":["zz"],"privileges":["indices:data/write/bulk"]}]}"#.to_string()),
        ("two", format!(r#"{{"indices":[{{"names":["a1","a2"],"privileges":[{run}]}},{{"names":["a2"],"privileges":["indices:data/write/delete"]}}]}}"#)),
        ("aliased", r#"{"indices":[{"names":["al"],"privileges":["write","read"]}]}"#.to_string()),
        ("noscroll", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/write/delete/byquery","indices:data/write/bulk","indices:data/read/search","indices:data/write/delete"]}]}"#.to_string()),
    ] {
        set_up(&c, &[("PUT", &format!("/_security/role/{name}"), &role), ("PUT", &format!("/_security/user/{name}"), &format!(r#"{{"password":"{name}-password-1","roles":["{name}"]}}"#))]).await;
    }
    let count = async |c: &Cluster, index: &str| {
        set_up(c, &[("POST", &format!("/{index}/_refresh"), "")]).await;
        call(c, "POST", &format!("/{index}/_count"), "", None).await.1.get("count").and_then(Value::as_i64).unwrap()
    };
    let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(-1);
    // `(id, reason)` of each failure, the shape checked: `{index, id, cause: {type, reason}, status}`.
    let failures = |v: &Value| -> Vec<(String, String)> {
        let list = v.get("failures").and_then(Value::as_array).unwrap_or_else(|| panic!("no failures in {}", v.to_json()));
        list.iter()
            .map(|f| {
                let keys: Vec<&str> = f.as_object().unwrap().keys().map(String::as_str).collect();
                assert_eq!(keys, ["index", "id", "cause", "status"], "{}", f.to_json());
                assert_eq!((f.get("status").and_then(Value::as_i64), f.pointer(&["cause", "type"]).and_then(Value::as_str)), (Some(403), Some("security_exception")), "{}", f.to_json());
                (format!("{}/{}", f.get("index").and_then(Value::as_str).unwrap(), f.get("id").and_then(Value::as_str).unwrap()), f.pointer(&["cause", "reason"]).and_then(Value::as_str).unwrap().to_string())
            })
            .collect()
    };
    let refused = |who: &str, action: &str, by: &str| format!("action [{action}] is unauthorized for user [{who}] with effective roles [{who}] on indices [a1], this action is granted by the index privileges [{by}]");
    let all = |action: &str, who: &str, by: &str| -> Vec<(String, String)> { (1..=3).map(|n| (format!("a1/{n}"), refused(who, action, by))).collect() };
    const DELETE: &str = "indices:data/write/delete";
    const INDEX: &str = "indices:data/write/index:op_type/index";

    // Every write of the batch is refused: nothing is written, and the answer is a by-query's.
    for (who, uri, action, by) in [
        ("noitem", "/a1/_delete_by_query", DELETE, "delete,write,all"),
        ("noitem", "/a1/_delete_by_query?conflicts=proceed", DELETE, "delete,write,all"),
        ("indexes", "/a1/_delete_by_query", DELETE, "delete,write,all"),
        ("noitem", "/a1/_update_by_query", INDEX, "create,index,write,all"),
        // An update by query's writes are index items: the update action isn't theirs.
        ("updates", "/a1/_update_by_query", INDEX, "create,index,write,all"),
        ("deletes", "/a1/_update_by_query", INDEX, "create,index,write,all"),
        ("noshard", "/a1/_delete_by_query", "indices:data/write/bulk[s]", "create_doc,create,delete,index,write,all"),
        // Through an alias the items are the index's: the grant on the alias isn't one on it.
        ("aliased", "/al/_delete_by_query", "indices:data/write/bulk[s]", "create_doc,create,delete,index,write,all"),
        ("aliased", "/al/_update_by_query", "indices:data/write/bulk[s]", "create_doc,create,delete,index,write,all"),
    ] {
        let (s, v) = call(&c, "POST", uri, MATCH_ALL, Some(who)).await;
        assert_eq!((s, field(&v, "total"), field(&v, "deleted"), field(&v, "batches")), (403, 3, 0, 1), "{who} {uri}: {}", v.to_json());
        assert_eq!(failures(&v), all(action, who, by), "{who} {uri}");
        assert!(v.get("updated").is_none_or(|u| u.as_i64() == Some(0)), "{who} {uri}: {}", v.to_json());
        let (_, docs) = call(&c, "POST", "/a1/_search?version=true&sort=n", MATCH_ALL, None).await;
        let versions: Vec<i64> = docs.pointer(&["hits", "hits"]).and_then(Value::as_array).unwrap().iter().filter_map(|h| h.get("_version").and_then(Value::as_i64)).collect();
        assert_eq!(versions, [1, 1, 1], "{who} {uri}: something was written");
    }
    // The run ends with the batch that failed: one document, one failure.
    let (s, v) = call(&c, "POST", "/a1/_delete_by_query?scroll_size=1", MATCH_ALL, Some("noitem")).await;
    assert_eq!((s, field(&v, "batches"), failures(&v).len()), (403, 1, 1), "{}", v.to_json());
    // Nothing found, nothing to refuse.
    let (s, v) = call(&c, "POST", "/a1/_delete_by_query", r#"{"query":{"term":{"n":99}}}"#, Some("noitem")).await;
    assert_eq!((s, field(&v, "total"), failures(&v).len()), (200, 0, 0), "{}", v.to_json());
    // As a task: the same failures in its response.
    let (s, v) = call(&c, "POST", "/a1/_delete_by_query?wait_for_completion=false", MATCH_ALL, Some("noitem")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let task = v.get("task").and_then(Value::as_str).unwrap().to_string();
    let mut done = Value::Null;
    for _ in 0..200 {
        done = call(&c, "GET", &format!("/_tasks/{task}"), "", None).await.1;
        if done.get("completed").and_then(Value::as_bool) == Some(true) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(failures(done.get("response").unwrap_or(&Value::Null)), all(DELETE, "noitem", "delete,write,all"), "{}", done.to_json());

    // The other writes of the batch are made. Two indices, the delete on one: its documents go.
    let (s, v) = call(&c, "POST", "/a1,a2/_delete_by_query", MATCH_ALL, Some("two")).await;
    assert_eq!((s, field(&v, "total"), field(&v, "deleted")), (403, 6, 3), "{}", v.to_json());
    let mut failed = failures(&v);
    failed.sort();
    assert_eq!(failed, all(DELETE, "two", "delete,write,all"));
    assert_eq!((count(&c, "a1").await, count(&c, "a2").await), (3, 0));
    seed(&c).await;
    // A script's delete among index items: each is its own item.
    let script = r#"{"query":{"match_all":{}},"script":{"source":"if (ctx._source.n == 2) { ctx.op = 'delete' } else { ctx._source.n += 10 }"}}"#;
    let (s, v) = call(&c, "POST", "/a1/_update_by_query", script, Some("indexes")).await;
    assert_eq!((s, field(&v, "updated"), field(&v, "deleted")), (403, 2, 0), "{}", v.to_json());
    assert_eq!(failures(&v), [("a1/2".to_string(), refused("indexes", DELETE, "delete,write,all"))]);
    set_up(&c, &[("POST", "/a1/_refresh", "")]).await;
    let (_, docs) = call(&c, "POST", "/a1/_search?sort=n", MATCH_ALL, None).await;
    let ns: Vec<i64> = docs.pointer(&["hits", "hits"]).and_then(Value::as_array).unwrap().iter().filter_map(|h| h.pointer(&["_source", "n"]).and_then(Value::as_i64)).collect();
    assert_eq!(ns, [2, 11, 13]);
    seed(&c).await;
    let (s, v) = call(&c, "POST", "/a1/_update_by_query", script, Some("deletes")).await;
    assert_eq!((s, field(&v, "updated"), field(&v, "deleted")), (403, 0, 1), "{}", v.to_json());
    assert_eq!(failures(&v), [("a1/1".to_string(), refused("deletes", INDEX, "create,index,write,all")), ("a1/3".to_string(), refused("deletes", INDEX, "create,index,write,all"))]);
    assert_eq!(count(&c, "a1").await, 2);
    seed(&c).await;

    // A second batch is read as the caller's scroll: without it by name the run stops there, a
    // plain 403, the first batch written. A run that needs no second batch doesn't ask.
    let (s, v) = call(&c, "POST", "/a1/_delete_by_query?max_docs=2&scroll_size=2", MATCH_ALL, Some("noscroll")).await;
    assert_eq!((s, field(&v, "deleted")), (200, 2), "{}", v.to_json());
    assert_eq!(count(&c, "a1").await, 1);
    seed(&c).await;
    let (s, v) = call(&c, "POST", "/a1/_delete_by_query", r#"{"query":{"term":{"n":99}}}"#, Some("noscroll")).await;
    assert_eq!((s, field(&v, "total")), (200, 0), "{}", v.to_json());
    let (s, v) = call(&c, "POST", "/a1/_delete_by_query?scroll_size=1", MATCH_ALL, Some("noscroll")).await;
    assert_eq!(s, 403, "{}", v.to_json());
    assert_eq!(v.pointer(&["error", "reason"]).and_then(Value::as_str), Some("action [indices:data/read/scroll] is unauthorized for user [noscroll] with effective roles [noscroll], this action is granted by the index privileges [read,all]"));
    assert!(v.get("failures").is_none(), "{}", v.to_json());
    assert_eq!(count(&c, "a1").await, 2);

    seed(&c).await;

    // A write a pipeline moves is an item of the index it lands in: the shard action and the
    // index item there, and its failure names that index. `create_doc` there adds documents and
    // rewrites none; a raw index action alone has no shard action.
    set_up(&c, &[("PUT", "/_ingest/pipeline/mv", r#"{"processors":[{"set":{"field":"_index","value":"a2"}}]}"#)]).await;
    for (name, on_a2) in [("mvcd", r#""create_doc""#), ("mvraw", r#""indices:data/write/index""#), ("mvidx", r#""index""#)] {
        let role = format!(r#"{{"indices":[{{"names":["a1"],"privileges":[{run},"indices:data/write/delete","indices:data/write/index"]}},{{"names":["a2"],"privileges":[{on_a2}]}}]}}"#);
        set_up(&c, &[("PUT", &format!("/_security/role/{name}"), &role), ("PUT", &format!("/_security/user/{name}"), &format!(r#"{{"password":"{name}-password-1","roles":["{name}"]}}"#))]).await;
    }
    let versions = async |c: &Cluster, index: &str| -> Vec<i64> {
        set_up(c, &[("POST", &format!("/{index}/_refresh"), "")]).await;
        let (_, docs) = call(c, "POST", &format!("/{index}/_search?version=true&sort=n"), MATCH_ALL, None).await;
        docs.pointer(&["hits", "hits"]).and_then(Value::as_array).unwrap().iter().filter_map(|h| h.get("_version").and_then(Value::as_i64)).collect()
    };
    let before = versions(&c, "a2").await;
    for (who, action, by) in [("mvcd", INDEX, "create,index,write,all"), ("mvraw", "indices:data/write/bulk[s]", "create_doc,create,delete,index,write,all")] {
        let (s, v) = call(&c, "POST", "/a1/_update_by_query?pipeline=mv", MATCH_ALL, Some(who)).await;
        assert_eq!((s, field(&v, "total"), field(&v, "updated")), (403, 3, 0), "{who}: {}", v.to_json());
        let want: Vec<(String, String)> = (1..=3).map(|n| (format!("a2/{n}"), format!("action [{action}] is unauthorized for user [{who}] with effective roles [{who}] on indices [a2], this action is granted by the index privileges [{by}]"))).collect();
        assert_eq!(failures(&v), want, "{who}");
        assert_eq!(versions(&c, "a2").await, before, "{who}: a2 was written");
    }
    let (s, v) = call(&c, "POST", "/a1/_update_by_query?pipeline=mv", MATCH_ALL, Some("mvidx")).await;
    assert_eq!((s, field(&v, "updated")), (200, 3), "{}", v.to_json());
    assert_eq!(versions(&c, "a2").await, before.iter().map(|v| v + 1).collect::<Vec<_>>());
    seed(&c).await;

    // `slices=auto` counts the shards of the indices the request names, as its caller, before
    // it searches them: on one of them at least, or a plain 403 naming them all. `read` holds
    // it, a raw search action doesn't, and a number of slices asks for nothing.
    for (name, role) in [
        ("noshards", format!(r#"{{"indices":[{{"names":["a1","a2"],"privileges":[{run},"indices:data/write/delete","indices:data/write/index"]}}]}}"#)),
        ("shards", format!(r#"{{"indices":[{{"names":["a1"],"privileges":[{run},"indices:data/write/delete","indices:admin/shards/search_shards"]}},{{"names":["a2"],"privileges":[{run},"indices:data/write/delete"]}}]}}"#)),
        ("named", r#"{"indices":[{"names":["a1"],"privileges":["read","write"]}]}"#.to_string()),
        ("copies", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/read/search","indices:data/read/scroll"]},{"names":["a2"],"privileges":["index","indices:data/write/reindex"]}]}"#.to_string()),
        ("copier", r#"{"indices":[{"names":["a1"],"privileges":["read"]},{"names":["a2"],"privileges":["index","indices:data/write/reindex"]}]}"#.to_string()),
    ] {
        set_up(&c, &[("PUT", &format!("/_security/role/{name}"), &role), ("PUT", &format!("/_security/user/{name}"), &format!(r#"{{"password":"{name}-password-1","roles":["{name}"]}}"#))]).await;
    }
    let no_shards = |who: &str, on: &str| format!("action [indices:admin/shards/search_shards] is unauthorized for user [{who}] with effective roles [{who}] on indices [{on}], this action is granted by the index privileges [read_cross_cluster,view_index_metadata,manage,read,all]");
    let reindex = r#"{"source":{"index":"a1"},"dest":{"index":"a2"}}"#;
    let before = (versions(&c, "a1").await, versions(&c, "a2").await);
    for (who, uri, body, on) in [
        ("noshards", "/a1/_delete_by_query?slices=auto", MATCH_ALL, "a1"),
        ("noshards", "/a1/_update_by_query?slices=auto", MATCH_ALL, "a1"),
        ("noshards", "/a1,a2/_delete_by_query?slices=auto", MATCH_ALL, "a1,a2"),
        ("noshards", "/a1/_delete_by_query?slices=auto", r#"{"query":{"term":{"n":99}}}"#, "a1"),
        ("copies", "/_reindex?slices=auto", reindex, "a1"),
    ] {
        let (s, v) = call(&c, "POST", uri, body, Some(who)).await;
        assert_eq!((s, v.pointer(&["error", "reason"]).and_then(Value::as_str)), (403, Some(no_shards(who, on).as_str())), "{who} {uri}: {}", v.to_json());
        assert_eq!((versions(&c, "a1").await, versions(&c, "a2").await), before, "{who} {uri}");
    }
    for (who, uri, body, deleted) in [
        ("noshards", "/a1/_delete_by_query?slices=2", MATCH_ALL, 3),
        ("shards", "/a1,a2/_delete_by_query?slices=auto", MATCH_ALL, 6),
        ("named", "/a1/_delete_by_query?slices=auto", MATCH_ALL, 3),
    ] {
        let (s, v) = call(&c, "POST", uri, body, Some(who)).await;
        assert_eq!((s, field(&v, "deleted")), (200, deleted), "{who} {uri}: {}", v.to_json());
        seed(&c).await;
    }
    let (s, v) = call(&c, "POST", "/_reindex?slices=auto", reindex, Some("copier")).await;
    assert_eq!((s, field(&v, "updated")), (200, 3), "{}", v.to_json());
    seed(&c).await;

    // The script runs for every document of a batch before any of them is written: one that
    // fails on the second document leaves the first as it was. Earlier batches stay written.
    let fails_on_2 = r#"{"query":{"match_all":{}},"script":{"source":"ctx._source.n = 10 / (ctx._source.n - 2)"}}"#;
    let before = (versions(&c, "a1").await, versions(&c, "a2").await);
    let (s, v) = call(&c, "POST", "/a1/_update_by_query", fails_on_2, None).await;
    assert_eq!(s, 400, "{}", v.to_json());
    assert_eq!(versions(&c, "a1").await, before.0);
    let (s, v) = call(&c, "POST", "/_reindex", r#"{"source":{"index":"a1"},"dest":{"index":"a2"},"script":{"source":"ctx._source.n = 10 / (ctx._source.n - 2)"}}"#, None).await;
    assert_eq!(s, 400, "{}", v.to_json());
    assert_eq!(versions(&c, "a2").await, before.1);
    let (s, v) = call(&c, "POST", "/a1/_update_by_query?scroll_size=1", fails_on_2, None).await;
    assert_eq!(s, 400, "{}", v.to_json());
    let written = versions(&c, "a1").await.iter().zip(&before.0).filter(|(now, then)| now != then).count();
    assert_eq!(written, 1, "the first batch stays written");

    // An OpenSearch-flavor cluster: the bulk and the scroll are cluster permissions, and a
    // shard's writes are one request, authorized as one.
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("byqios") };
    let os = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let basic = |user: &str| Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:Mt-pass-1234!"))));
    let os_seed = async |os: &Cluster| {
        for n in 1..=3 {
            let (s, v) = call_as(os, "PUT", &format!("/a1/_doc/{n}?refresh=true"), &format!(r#"{{"n":{n}}}"#), None).await;
            assert!(s < 300, "{}", v.to_json());
        }
    };
    assert!(call_as(&os, "PUT", "/a1", mapping, None).await.0 < 300);
    os_seed(&os).await;
    let composite = r#"["indices:data/write/bulk","indices:data/read/scroll","indices:data/read/scroll/clear"]"#;
    let by_query = r#""indices:data/write/delete/byquery","indices:data/write/update/byquery","indices:data/read/search""#;
    for (name, cluster, actions) in [
        ("o_noitem", composite, format!(r#"[{by_query},"indices:data/write/bulk[s]"]"#)),
        ("o_neither", composite, format!("[{by_query}]")),
        ("o_indexes", composite, format!(r#"[{by_query},"indices:data/write/bulk[s]","indices:data/write/index"]"#)),
        ("o_noscroll", r#"["indices:data/write/bulk"]"#, format!(r#"[{by_query},"indices:data/write/bulk[s]","indices:data/write/delete"]"#)),
    ] {
        for (uri, body) in [
            (format!("/_plugins/_security/api/roles/{name}"), format!(r#"{{"cluster_permissions":{cluster},"index_permissions":[{{"index_patterns":["a1"],"allowed_actions":{actions}}}]}}"#)),
            (format!("/_plugins/_security/api/internalusers/{name}"), format!(r#"{{"password":"Mt-pass-1234!","opendistro_security_roles":["{name}"]}}"#)),
        ] {
            let (s, v) = call_as(&os, "PUT", &uri, &body, None).await;
            assert!(s < 300, "{uri}: {s} {}", v.to_json());
        }
    }
    // A reindex's writes: `d1` takes index items and no delete.
    for (uri, body) in [
        ("/d1".to_string(), mapping.to_string()),
        ("/_plugins/_security/api/roles/o_copies".to_string(), r#"{"cluster_permissions":["indices:data/write/bulk","indices:data/read/scroll","indices:data/read/scroll/clear","indices:data/write/reindex"],"index_permissions":[{"index_patterns":["a1"],"allowed_actions":["indices:data/read/search"]},{"index_patterns":["d1"],"allowed_actions":["indices:data/write/bulk[s]","indices:data/write/index"]}]}"#.to_string()),
        ("/_plugins/_security/api/internalusers/o_copies".to_string(), r#"{"password":"Mt-pass-1234!","opendistro_security_roles":["o_copies"]}"#.to_string()),
    ] {
        let (s, v) = call_as(&os, "PUT", &uri, &body, None).await;
        assert!(s < 300, "{uri}: {s} {}", v.to_json());
    }
    for n in 1..=3 {
        assert!(call_as(&os, "PUT", &format!("/d1/_doc/{n}?refresh=true"), &format!(r#"{{"n":{n}}}"#), None).await.0 < 300);
    }
    let os_count = async |os: &Cluster| {
        call_as(os, "POST", "/a1/_refresh", "", None).await;
        call_as(os, "POST", "/a1/_count", "", None).await.1.get("count").and_then(Value::as_i64).unwrap()
    };
    // Each failure names every action the shard's request lacks: its own, then the items' as
    // they come.
    let delete_first = r#"{"query":{"match_all":{}},"script":{"source":"if (ctx._source.n == 1) { ctx.op = 'delete' } else { ctx._source.n += 10 }"}}"#;
    for (who, uri, body, missing) in [
        ("o_noitem", "/a1/_delete_by_query", MATCH_ALL, "indices:data/write/delete"),
        ("o_neither", "/a1/_delete_by_query", MATCH_ALL, "indices:data/write/bulk[s], indices:data/write/delete"),
        ("o_noitem", "/a1/_update_by_query", MATCH_ALL, "indices:data/write/index"),
        ("o_noitem", "/a1/_update_by_query", delete_first, "indices:data/write/delete, indices:data/write/index"),
        // The index items beside a delete the caller may not make aren't written either.
        ("o_indexes", "/a1/_update_by_query", delete_first, "indices:data/write/delete"),
    ] {
        let (s, v) = call_as(&os, "POST", uri, body, basic(who)).await;
        assert_eq!((s, field(&v, "total"), field(&v, "deleted"), field(&v, "updated").max(0)), (403, 3, 0, 0), "{who} {uri}: {}", v.to_json());
        let failed = failures(&v);
        assert_eq!(failed.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["a1/1", "a1/2", "a1/3"], "{who} {uri}");
        for (_, reason) in &failed {
            assert!(reason.starts_with(&format!("no permissions for [{missing}] and User [name={who}, ")), "{who} {uri}: {reason}");
        }
    }
    let (s, v) = call_as(&os, "POST", "/a1/_update_by_query", MATCH_ALL, basic("o_indexes")).await;
    assert_eq!((s, field(&v, "updated")), (200, 3), "{}", v.to_json());
    // `_bulk` itself, the same way: the index item fails with the delete beside it.
    let mut req = EsRequest::new("POST", "/_bulk");
    req.headers.push(("Authorization".into(), basic("o_indexes").unwrap()));
    req.headers.push(("Content-Type".into(), "application/x-ndjson".into()));
    req.body = bytes::Bytes::from_static(b"{\"index\":{\"_index\":\"a1\",\"_id\":\"1\"}}\n{\"n\":5}\n{\"delete\":{\"_index\":\"a1\",\"_id\":\"2\"}}\n");
    let r = search_es::handle(&os, req).await;
    let v = parse(&r.body).ok().flatten().unwrap_or(Value::Null);
    let items = v.get("items").and_then(Value::as_array).unwrap_or_else(|| panic!("{}", v.to_json()));
    for (item, op) in items.iter().zip(["index", "delete"]) {
        let reason = item.pointer(&[op, "error", "reason"]).and_then(Value::as_str).unwrap_or_default();
        assert!(item.pointer(&[op, "status"]).and_then(Value::as_i64) == Some(403) && reason.starts_with("no permissions for [indices:data/write/delete] and User [name=o_indexes, "), "{}", item.to_json());
    }
    assert_eq!(os_count(&os).await, 3);
    // A reindex's writes are shard requests too: the index items beside a delete the caller
    // may not make aren't written, and without the delete they are.
    let (s, v) = call_as(&os, "POST", "/_reindex", r#"{"source":{"index":"a1"},"dest":{"index":"d1"},"script":{"source":"if (ctx._source.n == 2) { ctx.op = 'delete' } else { ctx._source.n += 10 }"}}"#, basic("o_copies")).await;
    assert_eq!((s, field(&v, "updated"), field(&v, "deleted")), (403, 0, 0), "{}", v.to_json());
    let failed = failures(&v);
    assert_eq!(failed.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["d1/1", "d1/2", "d1/3"]);
    assert!(failed.iter().all(|(_, reason)| reason.starts_with("no permissions for [indices:data/write/delete] and User [name=o_copies, ")), "{failed:?}");
    call_as(&os, "POST", "/d1/_refresh", "", None).await;
    let (_, docs) = call_as(&os, "POST", "/d1/_search?sort=n", MATCH_ALL, None).await;
    let ns: Vec<i64> = docs.pointer(&["hits", "hits"]).and_then(Value::as_array).unwrap().iter().filter_map(|h| h.pointer(&["_source", "n"]).and_then(Value::as_i64)).collect();
    assert_eq!(ns, [1, 2, 3]);
    let (s, v) = call_as(&os, "POST", "/_reindex", r#"{"source":{"index":"a1"},"dest":{"index":"d1"}}"#, basic("o_copies")).await;
    assert_eq!((s, field(&v, "updated")), (200, 3), "{}", v.to_json());
    // `slices=auto` counts the shards there too, on every index (`indices_all` holds it; the
    // read and write action groups don't).
    let (s, v) = call_as(&os, "POST", "/a1/_update_by_query?slices=auto", MATCH_ALL, basic("o_indexes")).await;
    assert!(s == 403 && v.pointer(&["error", "reason"]).and_then(Value::as_str).is_some_and(|r| r.starts_with("no permissions for [indices:admin/shards/search_shards] and User [name=o_indexes, ")), "{s} {}", v.to_json());
    let (s, v) = call_as(&os, "POST", "/a1/_update_by_query?slices=2", MATCH_ALL, basic("o_indexes")).await;
    assert_eq!((s, field(&v, "updated")), (200, 3), "{}", v.to_json());
    assert_eq!(os_count(&os).await, 3);
    // The scroll: a cluster permission there. The first batch is written, then a plain 403.
    let (s, v) = call_as(&os, "POST", "/a1/_delete_by_query?scroll_size=2", MATCH_ALL, basic("o_noscroll")).await;
    assert!(s == 403 && v.pointer(&["error", "reason"]).and_then(Value::as_str).is_some_and(|r| r.starts_with("no permissions for [indices:data/read/scroll] and User [name=o_noscroll, ")), "{s} {}", v.to_json());
    assert_eq!(os_count(&os).await, 1);
}

/// A document's write is a one-item bulk request, and its item is authorized where the document
/// lands. A single-document index, create, delete or update asks for the bulk by name beside
/// its own action. A write an ingest pipeline moves (`_index`) is authorized at the index it
/// moves to as any item there: the shard action and the write's own action, an index or a
/// create, and the index's creation when nothing is there. So `create_doc` on the destination
/// adds documents through a pipeline and overwrites none (it did), a key shaped as roll's
/// `append` and `otel` keys still writes its creates, and a raw index action without the shard
/// action writes nothing there. As observed on Elasticsearch 9.5.5 and OpenSearch 3.9.
#[tokio::test]
async fn a_document_write_is_a_bulk_item_where_it_lands() {
    let c = Cluster::in_memory("moved").await;
    let mapping = r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#;
    set_up(&c, &[("PUT", "/a1", mapping), ("PUT", "/a2", mapping), ("PUT", "/d1", mapping)]).await;
    for i in ["a1", "a2"] {
        for n in 1..=3 {
            set_up(&c, &[("PUT", &format!("/{i}/_doc/{n}?refresh=true"), &format!(r#"{{"n":{n}}}"#))]).await;
        }
    }
    set_up(&c, &[
        ("PUT", "/_ingest/pipeline/mv", r#"{"processors":[{"set":{"field":"_index","value":"a2"}}]}"#),
        ("PUT", "/_ingest/pipeline/mvnew", r#"{"processors":[{"set":{"field":"_index","value":"a3new"}}]}"#),
    ])
    .await;
    for (name, role) in [
        // The bulk by name.
        ("del_nobulk", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/write/delete","indices:data/write/bulk[s]"]}]}"#),
        ("del_bulk", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/write/delete","indices:data/write/bulk"]}]}"#),
        ("idx_nobulk", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/write/index","indices:data/write/bulk[s]"]}]}"#),
        ("idx_bulk", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/write/index","indices:data/write/bulk"]}]}"#),
        ("upd_nobulk", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/write/update","indices:data/write/index","indices:data/write/bulk[s]","indices:data/read/get"]}]}"#),
        ("bulk_only", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/write/bulk"]}]}"#),
        // The bulk by name on another index: the name is all it takes.
        ("bulk_else", r#"{"indices":[{"names":["a1"],"privileges":["indices:data/write/delete","indices:data/write/bulk[s]","indices:data/write/index","indices:data/write/update","indices:data/read/get"]},{"names":["zz"],"privileges":["indices:data/write/bulk"]}]}"#),
        // A pipeline moves the write from `a1` to `a2`.
        ("named", r#"{"indices":[{"names":["a1"],"privileges":["index","read"]},{"names":["a2"],"privileges":["create_doc"]}]}"#),
        ("mvraw", r#"{"indices":[{"names":["a1"],"privileges":["index"]},{"names":["a2"],"privileges":["indices:data/write/index"]}]}"#),
        ("mvfull", r#"{"indices":[{"names":["a1"],"privileges":["index"]},{"names":["a2"],"privileges":["index"]}]}"#),
        // roll's `append` and `otel` keys: creates alone, wherever they land.
        ("ingest", r#"{"indices":[{"names":["a1","a2"],"privileges":["create_doc","auto_configure"]}]}"#),
        ("newidx", r#"{"indices":[{"names":["a1"],"privileges":["index"]},{"names":["a3new"],"privileges":["index"]}]}"#),
        ("copies", r#"{"indices":[{"names":["a1"],"privileges":["read"]},{"names":["d1"],"privileges":["index","indices:data/write/reindex"]},{"names":["a2"],"privileges":["create_doc"]}]}"#),
    ] {
        set_up(&c, &[("PUT", &format!("/_security/role/{name}"), role), ("PUT", &format!("/_security/user/{name}"), &format!(r#"{{"password":"{name}-password-1","roles":["{name}"]}}"#))]).await;
    }
    let reason = |v: &Value| v.pointer(&["error", "reason"]).and_then(Value::as_str).unwrap_or_default().to_string();
    let no_bulk = |who: &str| format!("action [indices:data/write/bulk] is unauthorized for user [{who}] with effective roles [{who}], this action is granted by the index privileges [create_doc,create,delete,index,write,all]");
    let refused = |who: &str, action: &str, on: &str, by: &str| format!("action [{action}] is unauthorized for user [{who}] with effective roles [{who}] on indices [{on}], this action is granted by the index privileges [{by}]");
    const SHARD: &str = "indices:data/write/bulk[s]";
    const INDEX_ITEM: &str = "indices:data/write/index:op_type/index";
    // `a2/1` as the owner sees it: `(n, version)`.
    let a2_1 = async |c: &Cluster| {
        let (_, v) = call(c, "GET", "/a2/_doc/1", "", None).await;
        (v.pointer(&["_source", "n"]).and_then(Value::as_i64), v.get("_version").and_then(Value::as_i64))
    };

    // A single-document write: its own action on its index, then the bulk by name, then its item.
    for (who, method, uri, body, want) in [
        ("del_nobulk", "DELETE", "/a1/_doc/3", "", Err(no_bulk("del_nobulk"))),
        ("bulk_only", "DELETE", "/a1/_doc/3", "", Err(refused("bulk_only", "indices:data/write/delete", "a1", "delete,write,all"))),
        ("del_bulk", "DELETE", "/a1/_doc/3", "", Ok(200)),
        ("bulk_else", "DELETE", "/a1/_doc/2", "", Ok(200)),
        ("idx_nobulk", "PUT", "/a1/_doc/7", r#"{"n":7}"#, Err(no_bulk("idx_nobulk"))),
        ("idx_nobulk", "PUT", "/a1/_create/8", r#"{"n":8}"#, Err(no_bulk("idx_nobulk"))),
        ("idx_nobulk", "POST", "/a1/_doc", r#"{"n":9}"#, Err(no_bulk("idx_nobulk"))),
        ("bulk_only", "PUT", "/a1/_doc/7", r#"{"n":7}"#, Err(refused("bulk_only", "indices:data/write/index", "a1", "create_doc,create,index,write,all"))),
        ("idx_bulk", "PUT", "/a1/_doc/7", r#"{"n":7}"#, Ok(201)),
        ("idx_bulk", "PUT", "/a1/_create/8", r#"{"n":8}"#, Ok(201)),
        ("idx_bulk", "POST", "/a1/_doc", r#"{"n":9}"#, Ok(201)),
        ("upd_nobulk", "POST", "/a1/_update/1", r#"{"doc":{"n":11}}"#, Err(no_bulk("upd_nobulk"))),
        ("bulk_else", "POST", "/a1/_update/1", r#"{"doc":{"n":11}}"#, Ok(200)),
    ] {
        let (s, v) = call(&c, method, uri, body, Some(who)).await;
        match want {
            Ok(status) => assert_eq!(s, status, "{who} {method} {uri}: {}", v.to_json()),
            Err(why) => assert_eq!((s, reason(&v)), (403, why), "{who} {method} {uri}"),
        }
    }

    // A write a pipeline moves to `a2`: an index item there needs the index item's action,
    // which `create_doc` doesn't hold, and the shard action, which a raw index action isn't.
    for (who, method, uri, body, want) in [
        ("named", "PUT", "/a1/_doc/1?pipeline=mv", r#"{"n":100}"#, Err(refused("named", INDEX_ITEM, "a2", "create,index,write,all"))),
        ("mvraw", "PUT", "/a1/_doc/1?pipeline=mv", r#"{"n":100}"#, Err(refused("mvraw", SHARD, "a2", "create_doc,create,delete,index,write,all"))),
        ("mvraw", "PUT", "/a1/_create/20?pipeline=mv", r#"{"n":100}"#, Err(refused("mvraw", SHARD, "a2", "create_doc,create,delete,index,write,all"))),
        // Nothing is at `a3new`: its creation is asked for first, and nothing is created.
        ("newidx", "PUT", "/a1/_doc/1?pipeline=mvnew", r#"{"n":100}"#, Err(refused("newidx", "indices:admin/auto_create", "a3new", "auto_configure,create_index,manage,all"))),
        // A create stays a create where it lands, an automatic id's too.
        ("named", "PUT", "/a1/_create/21?pipeline=mv", r#"{"n":21}"#, Ok(201)),
        ("named", "POST", "/a1/_doc?pipeline=mv", r#"{"n":22}"#, Ok(201)),
        ("ingest", "PUT", "/a1/_create/23?pipeline=mv", r#"{"n":23}"#, Ok(201)),
        ("ingest", "POST", "/a1/_doc?pipeline=mv", r#"{"n":24}"#, Ok(201)),
        ("ingest", "PUT", "/a1/_create/1?pipeline=mv", r#"{"n":25}"#, Ok(409)),
    ] {
        let (s, v) = call(&c, method, uri, body, Some(who)).await;
        match want {
            Ok(status) => {
                assert_eq!(s, status, "{who} {method} {uri}: {}", v.to_json());
                assert!(s != 201 || v.get("_index").and_then(Value::as_str) == Some("a2"), "{who} {method} {uri}: {}", v.to_json());
            }
            Err(why) => assert_eq!((s, reason(&v)), (403, why), "{who} {method} {uri}"),
        }
        assert_eq!(a2_1(&c).await, (Some(1), Some(1)), "{who} {method} {uri}: a2/1 was rewritten");
    }
    assert_eq!(call(&c, "GET", "/a3new", "", None).await.0, 404);
    // The index's default pipeline moves it the same way.
    set_up(&c, &[("PUT", "/a1/_settings", r#"{"index.default_pipeline":"mv"}"#)]).await;
    let (s, v) = call(&c, "PUT", "/a1/_doc/1", r#"{"n":100}"#, Some("named")).await;
    assert_eq!((s, reason(&v)), (403, refused("named", INDEX_ITEM, "a2", "create,index,write,all")));
    set_up(&c, &[("PUT", "/a1/_settings", r#"{"index.default_pipeline":null}"#)]).await;
    // `_bulk`: the item is refused under the index it moved to, and the create beside it is made.
    let bulk = async |c: &Cluster, who: &str, query: &str, lines: &'static str| {
        let mut req = EsRequest::new("POST", &format!("/_bulk{query}"));
        req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{who}:{who}-password-1")))));
        req.headers.push(("Content-Type".into(), "application/x-ndjson".into()));
        req.body = bytes::Bytes::from_static(lines.as_bytes());
        let r = search_es::handle(c, req).await;
        parse(&r.body).ok().flatten().unwrap_or(Value::Null)
    };
    let v = bulk(&c, "named", "?pipeline=mv", "{\"index\":{\"_index\":\"a1\",\"_id\":\"1\"}}\n{\"n\":5}\n{\"create\":{\"_index\":\"a1\",\"_id\":\"30\"}}\n{\"n\":30}\n").await;
    let items = v.get("items").and_then(Value::as_array).unwrap_or_else(|| panic!("{}", v.to_json()));
    assert_eq!(
        (items[0].pointer(&["index", "_index"]).and_then(Value::as_str), items[0].pointer(&["index", "status"]).and_then(Value::as_i64), items[0].pointer(&["index", "error", "reason"]).and_then(Value::as_str).map(str::to_string)),
        (Some("a2"), Some(403), Some(refused("named", INDEX_ITEM, "a2", "create,index,write,all"))),
        "{}",
        v.to_json()
    );
    assert_eq!((items[1].pointer(&["create", "_index"]).and_then(Value::as_str), items[1].pointer(&["create", "status"]).and_then(Value::as_i64)), (Some("a2"), Some(201)), "{}", v.to_json());
    assert_eq!(a2_1(&c).await, (Some(1), Some(1)));
    // A reindex whose destination's pipeline moves its writes: each failure names where it went.
    set_up(&c, &[("POST", "/a1/_refresh", "")]).await;
    let (s, v) = call(&c, "POST", "/_reindex", r#"{"source":{"index":"a1","query":{"ids":{"values":["7"]}}},"dest":{"index":"d1","pipeline":"mv"}}"#, Some("copies")).await;
    assert_eq!(s, 403, "{}", v.to_json());
    let failed: Vec<(Option<&str>, Option<&str>)> =
        v.get("failures").and_then(Value::as_array).unwrap().iter().map(|f| (f.get("index").and_then(Value::as_str), f.pointer(&["cause", "reason"]).and_then(Value::as_str))).collect();
    assert_eq!(failed, [(Some("a2"), Some(refused("copies", INDEX_ITEM, "a2", "create,index,write,all").as_str()))]);
    assert_eq!(a2_1(&c).await, (Some(1), Some(1)));
    // With the index item's action there, it is written.
    let (s, v) = call(&c, "PUT", "/a1/_doc/1?pipeline=mv", r#"{"n":100}"#, Some("mvfull")).await;
    assert_eq!((s, v.get("_index").and_then(Value::as_str)), (200, Some("a2")), "{}", v.to_json());
    assert_eq!(a2_1(&c).await, (Some(100), Some(2)));
    // Where it lands is named by a role's index names as Elasticsearch reads them (`?` one
    // character, `/…/` a regular expression): a pattern that names `a2` holds the item there,
    // and one that doesn't leaves the caller without the shard action.
    for (name, role) in [
        ("mvpattern", r#"{"indices":[{"names":["a?"],"privileges":["index"]}]}"#),
        ("mvregexp", r#"{"indices":[{"names":["a1"],"privileges":["index"]},{"names":["/a[0-9]/"],"privileges":["create_doc"]}]}"#),
        ("mvother", r#"{"indices":[{"names":["a1"],"privileges":["index"]},{"names":["/a[13]/","a??"],"privileges":["index"]}]}"#),
    ] {
        set_up(&c, &[("PUT", &format!("/_security/role/{name}"), role), ("PUT", &format!("/_security/user/{name}"), &format!(r#"{{"password":"{name}-password-1","roles":["{name}"]}}"#))]).await;
    }
    for (who, want) in [("mvregexp", refused("mvregexp", INDEX_ITEM, "a2", "create,index,write,all")), ("mvother", refused("mvother", SHARD, "a2", "create_doc,create,delete,index,write,all"))] {
        let (s, v) = call(&c, "PUT", "/a1/_doc/1?pipeline=mv", r#"{"n":200}"#, Some(who)).await;
        assert_eq!((s, reason(&v)), (403, want), "{who}");
        assert_eq!(a2_1(&c).await, (Some(100), Some(2)), "{who}");
    }
    let (s, v) = call(&c, "PUT", "/a1/_doc/1?pipeline=mv", r#"{"n":200}"#, Some("mvpattern")).await;
    assert_eq!((s, v.get("_index").and_then(Value::as_str)), (200, Some("a2")), "{}", v.to_json());
    assert_eq!(a2_1(&c).await, (Some(200), Some(3)));

    // An OpenSearch-flavor cluster: the bulk is a cluster permission, and the moved write needs
    // the shard action and the index action where it lands.
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("movedos") };
    let os = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let basic = |user: &str| Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:Mt-pass-1234!"))));
    let writes = r#"["indices:data/write/bulk[s]","indices:data/write/index"]"#;
    let mut setup: Vec<(String, String)> = vec![
        ("/a1".into(), mapping.into()),
        ("/a2".into(), mapping.into()),
        ("/a2/_doc/1?refresh=true".into(), r#"{"n":1}"#.into()),
        ("/_ingest/pipeline/mv".into(), r#"{"processors":[{"set":{"field":"_index","value":"a2"}}]}"#.into()),
    ];
    for (name, cluster, on_a2) in [("m_idx", r#"["indices:data/write/bulk"]"#, r#"["indices:data/write/index"]"#), ("m_shard", r#"["indices:data/write/bulk"]"#, r#"["indices:data/write/bulk[s]"]"#), ("m_full", r#"["indices:data/write/bulk"]"#, writes), ("m_nobulk", "[]", writes)] {
        setup.push((format!("/_plugins/_security/api/roles/{name}"), format!(r#"{{"cluster_permissions":{cluster},"index_permissions":[{{"index_patterns":["a1"],"allowed_actions":{writes}}},{{"index_patterns":["a2"],"allowed_actions":{on_a2}}}]}}"#)));
        setup.push((format!("/_plugins/_security/api/internalusers/{name}"), format!(r#"{{"password":"Mt-pass-1234!","opendistro_security_roles":["{name}"]}}"#)));
    }
    for (uri, body) in &setup {
        let (s, v) = call_as(&os, "PUT", uri, body, None).await;
        assert!(s < 300, "{uri}: {s} {}", v.to_json());
    }
    for (who, uri, want) in [
        ("m_idx", "/a1/_doc/1?pipeline=mv", Err("indices:data/write/bulk[s]")),
        ("m_shard", "/a1/_doc/1?pipeline=mv", Err("indices:data/write/index")),
        ("m_nobulk", "/a1/_doc/1", Err("indices:data/write/bulk")),
        ("m_full", "/a1/_doc/1?pipeline=mv", Ok(200)),
    ] {
        let (s, v) = call_as(&os, "PUT", uri, r#"{"n":100}"#, basic(who)).await;
        match want {
            Ok(status) => assert_eq!((s, v.get("_index").and_then(Value::as_str)), (status, Some("a2")), "{who} {uri}: {}", v.to_json()),
            Err(missing) => assert!(s == 403 && reason(&v).starts_with(&format!("no permissions for [{missing}] and User [name={who}, ")), "{who} {uri}: {s} {}", v.to_json()),
        }
    }
}
