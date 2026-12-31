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

/// A request's answer as its status and bytes.
async fn call_bytes(c: &Cluster, method: &str, uri: &str, body: &str, auth: Option<String>) -> (u16, String) {
    let mut req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    if let Some(a) = auth {
        req.headers.push(("Authorization".into(), a));
    }
    let r = search_es::handle(c, req).await;
    (r.status, String::from_utf8_lossy(&r.body).into_owned())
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
        ("PUT", "/shared/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","peer":"k9","body":"quiet harbor","sug":"seal","at":"2026-01-01"}"#),
        ("PUT", "/shared/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","code":"k9","body":"quiet harbor pelican","sug":"seabird","at":"2026-02-01"}"#),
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
        // (A role query's reader is answered as Elasticsearch answers it: below.)
        ("POST", "/pub-a/_pit?keep_alive=1m", r#"{"index_filter":{"range":{"at":{"gte":"2026-02-01"}}}}"#, 200, r#""skipped":0"#, false),
        // Buckets of the terms no matched document holds.
        ("POST", "/pub-a/_search", r#"{"size":0,"aggs":{"t":{"terms":{"field":"note","min_doc_count":0}}}}"#, 200, "b-only", true),
        // The other side of a join: a's answer's parent is b's, a's question's child is b's.
        ("POST", "/fam-a/_search", r#"{"query":{"has_parent":{"parent_type":"question","query":{"match_all":{}},"inner_hits":{}}}}"#, 200, "b-parent", true),
        ("POST", "/fam-a/_search", r#"{"size":0,"aggs":{"c":{"children":{"type":"answer"},"aggs":{"t":{"top_hits":{}}}}}}"#, 200, "b-child", true),
        // The shard's statistics for a term the caller types.
        ("POST", "/pub-a/_termvectors", r#"{"doc":{"body":"pelican"},"term_statistics":true}"#, 400, "doc_freq", false),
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
    // `index_filter` on field caps and `_terms_enum` says nothing of the documents an alias
    // hides from the reader it bounds: the answer is the same whether or not one matches (a
    // reader by name sees the difference: a date range is what a shard's values decide).
    let lists = |from: &str| format!(r#"{{"index_filter":{{"range":{{"at":{{"gte":"{from}"}}}}}}}}"#);
    let enums = |from: &str| format!(r#"{{"field":"note","index_filter":{{"range":{{"at":{{"gte":"{from}"}}}}}}}}"#);
    for (api, body) in [("_field_caps?fields=note", &lists as &dyn Fn(&str) -> String), ("_terms_enum", &enums as &dyn Fn(&str) -> String)] {
        let (hit, miss) = (body("2026-02-01"), body("2028-01-01"));
        let by_name = (call(&c, "POST", &format!("/pub-a/{api}"), &hit, None).await.1.to_json(), call(&c, "POST", &format!("/pub-a/{api}"), &miss, None).await.1.to_json());
        assert_ne!(by_name.0, by_name.1, "{api}: a reader of the index by name");
        let bounded = [
            ("the role", call(&c, "POST", &format!("/pub-a/{api}"), &hit, Some("pub")).await, call(&c, "POST", &format!("/pub-a/{api}"), &miss, Some("pub")).await),
            ("the per-index route", call_scoped(&c, "POST", &format!("/pub-a/{api}"), &hit, "pub-a").await, call_scoped(&c, "POST", &format!("/pub-a/{api}"), &miss, "pub-a").await),
        ];
        for (who, (s, with), (_, without)) in bounded {
            assert!(s == 200 && with.to_json() == without.to_json(), "{who}, {api}: {s} {} / {}", with.to_json(), without.to_json());
        }
    }
    // A role query's reader is answered as Elasticsearch 9.5.5 answers it (the fixture
    // `security_read_parity`): an `index_filter` is decided on the shard's own bounds, as for
    // a reader of every document, and on nothing else of the shard; `_terms_enum` reads no
    // shard; a point in time holds the shard; term vectors print the shard's statistics.
    let indices = |v: &Value| v.get("indices").map(Value::to_json).unwrap_or_default();
    for (from, listed) in [("2026-02-01", r#"["shared"]"#), ("2028-01-01", "[]")] {
        let (s, v) = call(&c, "POST", "/shared/_field_caps?fields=note", &lists(from), Some("dls")).await;
        assert!(s == 200 && indices(&v) == listed, "a role query, field caps from {from}: {s} {}", v.to_json());
        let (s, v) = call(&c, "POST", "/shared/_terms_enum", &enums(from), Some("dls")).await;
        assert!(s == 200 && v.get("terms").map(Value::to_json).as_deref() == Some("[]"), "a role query, _terms_enum from {from}: {s} {}", v.to_json());
    }
    // What a shard's values never decide answers the same whatever the hidden documents hold.
    for filter in [r#"{"term":{"note":"b-only"}}"#, r#"{"term":{"note":"zz"}}"#, r#"{"prefix":{"note":"b-"}}"#, r#"{"exists":{"field":"code"}}"#, r#"{"range":{"note":{"gte":"b"}}}"#] {
        let (s, v) = call(&c, "POST", "/shared/_field_caps?fields=note", &format!(r#"{{"index_filter":{filter}}}"#), Some("dls")).await;
        assert!(s == 200 && indices(&v) == r#"["shared"]"#, "a role query, field caps on {filter}: {s} {}", v.to_json());
        let (s, v) = call(&c, "POST", "/shared/_pit?keep_alive=1m", &format!(r#"{{"index_filter":{filter}}}"#), Some("dls")).await;
        assert!(s == 200 && v.to_json().contains(r#""skipped":0"#), "a role query, a point in time on {filter}: {s} {}", v.to_json());
    }
    let (s, v) = call(&c, "POST", "/shared/_termvectors", r#"{"doc":{"body":"pelican"},"term_statistics":true}"#, Some("dls")).await;
    assert!(s == 200 && v.to_json().contains(r#""doc_freq":1"#), "a role query, term vectors: {s} {}", v.to_json());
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
    // Elasticsearch's role queries do. While `hidden` is in no mapping the restriction matches
    // nothing, under its negation too (on Elasticsearch a negated clause on an unmapped
    // field excludes nothing): what the field means is whoever maps it next to say.
    let plain = r#"{"bool":{"must_not":{"term":{"hidden":"yes"}}}}"#;
    for (who, (s, v)) in negated(&c, plain).await.into_iter().filter(|(who, _)| !who.ends_with("no document")) {
        let t = v.to_json();
        assert!((s == 200 || s == 404) && !t.contains("a-only") && !t.contains("b-only"), "{who}, hidden unmapped: {s} {t}");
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
const NOT_HIDDEN: &str = r#"{"bool":{"must_not":{"term":{"hidden":"yes"}}}}"#;

fn reads_only_a(what: &str, (s, v): (u16, Value)) {
    let t = v.to_json();
    assert!(s == 200 && t.contains("a-only") && !t.contains("b-only") && !t.contains("b-new"), "{what}: {s} {t}");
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

/// A write maps a `passthrough` object's new leaf whose bare name is a runtime field's, as
/// Elasticsearch does (`fixtures/rest/passthrough_runtime_name.json`): the leaf is searched by
/// its full path, and the bare name stays the runtime field's, so a restriction on the runtime
/// field reads what it read. The operator's write says `yes` in the leaf of a document the
/// runtime field says `no` of. The reader's own such write is refused: its restriction names
/// a runtime field with a script, which reads fields the name doesn't spell, so under it a
/// writer maps no field (`dls_invariant.rs`).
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
    assert!(s == 403 && v.to_json().contains("document restriction"), "the reader's own write, under a restriction on a scripted runtime field: {s} {}", v.to_json());
    let (s, v) = call(&c, "PUT", "/pw/_doc/w?refresh=true", r#"{"tenant":"a","note":"w-only","attrs":{"hidden":"yes"}}"#, None).await;
    assert!(s < 300, "the operator's write: {s} {}", v.to_json());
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
    // So the reader's restriction reads the runtime field: the new document shows, and the
    // hidden tenant's document doesn't, by a search, a count and a get.
    assert_eq!(seen(call(&c, "POST", "/pw/_search", MATCH_ALL, Some("pw")).await), ["a-only", "w-only"], "the reader after the write");
    let (s, v) = call(&c, "POST", "/pw/_count", MATCH_ALL, Some("pw")).await;
    assert!(s == 200 && v.get("count").and_then(Value::as_i64) == Some(2), "the reader's count: {s} {}", v.to_json());
    assert_eq!(call(&c, "GET", "/pw/_doc/b", "", Some("pw")).await.0, 404, "the hidden document by id");
    // Zero-count buckets list the terms of the documents the reader sees.
    let (s, v) = call(&c, "POST", "/pw/_search", r#"{"size":0,"aggs":{"t":{"terms":{"field":"note","min_doc_count":0}}}}"#, Some("pw")).await;
    let t = v.to_json();
    assert!(s == 200 && t.contains("a-only") && t.contains("w-only") && !t.contains("b-only"), "zero-count buckets: {s} {t}");
}

/// A key an API key makes is limited as its maker is: by its owner's roles, and by what
/// limited every one of its makers (their own descriptors, with their queries). It was
/// limited by its owner's roles alone, so a key held to a role query made itself one that
/// read every document (review 4 of #2796, H1; Elasticsearch refuses such a create).
#[tokio::test]
async fn a_key_an_api_key_makes_is_limited_as_its_maker_is() {
    use search_es::xpack::security::api_keys::{KEYS, MADE_BY, MAKERS, PAYER_REALM, RESETTLED, Settled, authenticate, resettle_keys_made_by_keys, settle_keys_made_by_keys};
    let c = Cluster::in_memory("rs").await;
    set_up(&c, &[
        ("PUT", "/kk-1", &format!(r#"{{"mappings":{{"properties":{{{TENANT_NOTE}}}}}}}"#)),
        ("PUT", "/kk-1/_doc/a?refresh=true", DOC_A),
        ("PUT", "/kk-1/_doc/a2?refresh=true", r#"{"tenant":"a","note":"a2-only"}"#),
        ("PUT", "/kk-1/_doc/b?refresh=true", DOC_B),
        ("PUT", "/_security/role/kko", r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["kk*"],"privileges":["all"]}]}"#),
        ("PUT", "/_security/user/kko", r#"{"password":"kko-password-1","roles":["kko"]}"#),
    ])
    .await;
    let key_of = |v: &Value| vec![("Authorization", format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap_or_default()))];
    let id_of = |v: &Value| v.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    // What a caller reads of the index: the notes, sorted.
    let reads = |auth: Vec<(&'static str, String)>| {
        let c = &c;
        async move {
            let (s, v) = call_with(c, "POST", "/kk-1/_search", MATCH_ALL, &auth).await;
            let t = v.to_json();
            let seen: Vec<&str> = ["a-only", "a2-only", "b-only"].into_iter().filter(|n| t.contains(&format!(r#""note":"{n}""#))).collect();
            format!("{s} {}", seen.join(","))
        }
    };
    let record = |id: &str| c.state().metadata.xpack.get(KEYS, id).cloned().unwrap_or(Value::Null);
    let tenant_a = r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["kk*"],"privileges":["read","write","auto_configure"],"query":{"term":{"tenant":"a"}}}]}"#;
    let (s, v) = call(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"k1","role_descriptors":{{"r":{tenant_a}}}}}"#), Some("kko")).await;
    assert_eq!(s, 200, "the owner's key: {}", v.to_json());
    let (k1_id, k1) = (id_of(&v), key_of(&v));
    assert_eq!(reads(k1.clone()).await, "200 a-only,a2-only", "the narrowed key");
    assert!(record(&k1_id).get(MAKERS).is_none() && record(&k1_id).get(MADE_BY).is_none(), "a user's key has no maker");

    // A key of the key's: with descriptors of its own that say no query, and with none.
    let (s, v) = call_with(&c, "POST", "/_security/api_key", r#"{"name":"k2","role_descriptors":{"r":{"indices":[{"names":["kk*"],"privileges":["read","write","auto_configure"]}]}}}"#, &k1).await;
    assert_eq!(s, 200, "a key makes a key with a descriptor: {}", v.to_json());
    let (k2_id, k2) = (id_of(&v), key_of(&v));
    assert_eq!(reads(k2.clone()).await, "200 a-only,a2-only", "the key's key with a descriptor of its own");
    let (s, v) = call_with(&c, "PUT", "/_security/api_key", r#"{"name":"k3"}"#, &k1).await;
    assert_eq!(s, 200, "a key makes a key with no descriptor: {}", v.to_json());
    assert_eq!(reads(key_of(&v)).await, "200 a-only,a2-only", "the key's key with no descriptor");
    assert_eq!(call_with(&c, "GET", "/kk-1/_doc/b", "", &k2).await.0, 404, "the hidden document by id, for the key's key");
    // Its maker is on record, and so is what limited it.
    let r = record(&k2_id);
    assert_eq!(r.get(MADE_BY).and_then(Value::as_str), Some(k1_id.as_str()), "the maker's id");
    assert!(r.get(MAKERS).and_then(Value::as_array).is_some_and(|m| m.len() == 1 && m[0].to_json().contains("tenant")), "the maker's descriptors: {}", r.to_json());
    // The key's key is a writer under a restriction: what it types is on record.
    let (s, v) = call_with(&c, "PUT", "/kk-1/_doc/w", r#"{"tenant":"a","level":"1"}"#, &k2).await;
    assert_eq!(s, 201, "the key's key writes a new field: {}", v.to_json());
    assert!(c.state().metadata.indices["kk-1"].typed_by_restricted.contains("level"), "the field the key's key typed is recorded");

    // Three keys deep, each narrower: the third does nothing any of the two before couldn't.
    let not_a2 = r#"{"cluster":["manage_own_api_key"],"indices":[{"names":["kk*"],"privileges":["read"],"query":{"bool":{"must_not":{"term":{"note":"a2-only"}}}}}]}"#;
    let (s, v) = call_with(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"kb","role_descriptors":{{"r":{not_a2}}}}}"#), &k1).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (kb_id, kb) = (id_of(&v), key_of(&v));
    assert_eq!(reads(kb.clone()).await, "200 a-only", "the second key: its maker's query and its own");
    let (s, v) = call_with(&c, "POST", "/_security/api_key", r#"{"name":"kc"}"#, &kb).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (kc_id, kc) = (id_of(&v), key_of(&v));
    assert_eq!(reads(kc.clone()).await, "200 a-only", "the third key: both its makers' queries");
    let r = record(&kc_id);
    assert!(r.get(MADE_BY).and_then(Value::as_str) == Some(kb_id.as_str()) && r.get(MAKERS).and_then(Value::as_array).is_some_and(|m| m.len() == 2), "the third key's makers: {}", r.to_json());
    // A privilege a maker didn't hold is not the key's key's to hold: the second key has no
    // write, so neither has the third, whatever the owner's roles grant.
    assert_eq!(call_with(&c, "PUT", "/kk-1/_doc/x", r#"{"tenant":"a"}"#, &kc).await.0, 403, "the third key writes");
    // A key whose maker can't make keys makes none.
    assert_eq!(call_with(&c, "POST", "/_security/api_key", r#"{"name":"no"}"#, &k2).await.0, 403, "a key with no key-making privilege of its own");

    // Keys an API key made before their makers' limits were carried, as their records were
    // written: the realm reads `_es_api_key`, and nothing says which key made them.
    set_up(&c, &[
        ("PUT", "/_security/user/kkp", r#"{"password":"kkp-password-1","roles":["kko"]}"#),
        ("PUT", "/_security/user/kkq", r#"{"password":"kkq-password-1","roles":["kko"]}"#),
        ("PUT", "/_security/user/kkn", r#"{"password":"kkn-password-1","roles":["kko"]}"#),
        ("PUT", "/_security/user/kkl", r#"{"password":"kkl-password-1","roles":["kko"]}"#),
        ("PUT", "/_security/user/kkm", r#"{"password":"kkm-password-1","roles":["kko"]}"#),
    ])
    .await;
    // kkp's keys have no descriptors; kkq has one key, narrowed; kkn has none of its own.
    assert_eq!(call(&c, "POST", "/_security/api_key", r#"{"name":"plain"}"#, Some("kkp")).await.0, 200);
    let (s, v) = call(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"one","role_descriptors":{{"r":{tenant_a}}}}}"#), Some("kkq")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let one = id_of(&v);
    let old = |name: &'static str, user: &'static str, descriptors: &'static str| {
        let c = &c;
        async move {
            let (s, v) = call(c, "POST", "/_security/api_key", &format!(r#"{{"name":"{name}","role_descriptors":{descriptors}}}"#), Some(user)).await;
            assert_eq!(s, 200, "{}", v.to_json());
            let id = v.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            let key = id.clone();
            c.update(move |st| {
                if let Some(Value::Obj(m)) = search_es::xpack::store::family_mut(st, KEYS).get_mut(&key) {
                    m.insert("realm".into(), "_es_api_key".into());
                    m.insert("realm_type".into(), "_es_api_key".into());
                    m.insert(PAYER_REALM.into(), "default_native".into());
                }
                Ok(())
            })
            .await
            .unwrap();
            (id, vec![("Authorization", format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap_or_default()))])
        }
    };
    const READS: &str = r#"{"r":{"indices":[{"names":["kk*"],"privileges":["read"]}]}}"#;
    // kko has several keys with descriptors (k1, k2's, kb): which made this one isn't known.
    let (ambiguous, ambiguous_auth) = old("o2", "kko", READS).await;
    // kkq has one: it made this one.
    let (rebuilt, rebuilt_auth) = old("q2", "kkq", READS).await;
    // kkp's only key has no descriptors: this one is no wider than its maker.
    let (harmless, harmless_auth) = old("p2", "kkp", "{}").await;
    // kkn has no other key on record. And its next key's one possible maker is that key,
    // whose own limits can't be told: neither can this one's.
    let (orphan, orphan_auth) = old("n2", "kkn", READS).await;
    let (orphans, orphans_auth) = old("n3", "kkn", READS).await;
    // kkl has a key with no descriptors, and a narrowed key made after this one by its
    // record: a maker's `creation` is its node's clock, so it is a possible maker all the same.
    assert_eq!(call(&c, "POST", "/_security/api_key", r#"{"name":"plain"}"#, Some("kkl")).await.0, 200);
    let (later, later_auth) = old("l2", "kkl", READS).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_eq!(call(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"late","role_descriptors":{{"r":{tenant_a}}}}}"#), Some("kkl")).await.0, 200);
    // kkm has a narrowed key, and two keys older still, with no realm of their person on
    // record: which keys are their person's can't be told, so neither answers for the other.
    assert_eq!(call(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"one","role_descriptors":{{"r":{tenant_a}}}}}"#), Some("kkm")).await.0, 200);
    let (older, older_auth) = old("m2", "kkm", READS).await;
    let (oldest, oldest_auth) = old("m3", "kkm", "{}").await;
    let no_realm = [older.clone(), oldest.clone()];
    c.update(move |st| {
        for id in &no_realm {
            if let Some(Value::Obj(m)) = search_es::xpack::store::family_mut(st, KEYS).get_mut(id) {
                m.shift_remove(PAYER_REALM);
            }
        }
        Ok(())
    })
    .await
    .unwrap();
    // And one whose own descriptors grant nothing.
    let (nothing, _) = old("o6", "kko", r#"{"r":{}}"#).await;
    assert_eq!(reads(rebuilt_auth.clone()).await, "200 a-only,a2-only,b-only", "before: the key a narrowed key made reads what its maker doesn't");
    let mut settled = settle_keys_made_by_keys(&c).await.unwrap();
    settled.rebuilt.sort();
    settled.invalidated.sort();
    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };
    assert_eq!(settled, Settled { rebuilt: sorted(vec![rebuilt.clone(), harmless.clone(), nothing.clone()]), invalidated: sorted(vec![ambiguous, orphan, orphans, later, older, oldest]) }, "what was settled");
    assert_eq!(reads(rebuilt_auth).await, "200 a-only,a2-only", "the key whose one possible maker is narrowed: limited as that maker now");
    assert_eq!(record(&rebuilt).get(MADE_BY).and_then(Value::as_str), Some(one.as_str()), "its maker, on record now");
    assert_eq!(reads(harmless_auth).await, "200 a-only,a2-only,b-only", "the key of a user with no narrowed key: as before");
    assert!(record(&harmless).get(MAKERS).and_then(Value::as_array).is_some_and(|m| m.is_empty()), "with no limit of a maker's");
    for auth in [ambiguous_auth, orphan_auth, orphans_auth, later_auth, older_auth, oldest_auth] {
        assert_eq!(reads(auth).await, "401 ", "an invalidated key");
    }
    assert_eq!(reads(k1.clone()).await, "200 a-only,a2-only", "the narrowed key itself, still");
    assert_eq!(reads(kc.clone()).await, "200 a-only", "a key made with its makers on record, untouched");
    assert_eq!(settle_keys_made_by_keys(&c).await.unwrap(), Settled::default(), "a second load finds nothing");

    // Keys an earlier settlement left with no limit (an empty list of makers' limits and no
    // maker on record) are settled once more: that one asked the records' clocks which key
    // came first, and a narrowed maker whose node ran behind read as made later.
    set_up(&c, &[
        ("PUT", "/_security/user/kkr", r#"{"password":"kkr-password-1","roles":["kko"]}"#),
        ("PUT", "/_security/user/kks", r#"{"password":"kks-password-1","roles":["kko"]}"#),
    ])
    .await;
    let unlimited = |ids: Vec<String>| {
        let c = &c;
        async move {
            c.update(move |st| {
                for id in &ids {
                    if let Some(Value::Obj(m)) = search_es::xpack::store::family_mut(st, KEYS).get_mut(id) {
                        m.insert(MAKERS.into(), Value::Arr(Vec::new()));
                    }
                }
                Ok(())
            })
            .await
            .unwrap()
        }
    };
    // kkr has a key with no descriptors and a narrowed one: either made this key.
    assert_eq!(call(&c, "POST", "/_security/api_key", r#"{"name":"plain"}"#, Some("kkr")).await.0, 200);
    assert_eq!(call(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"narrow","role_descriptors":{{"r":{tenant_a}}}}}"#), Some("kkr")).await.0, 200);
    let (wrong, wrong_auth) = old("r2", "kkr", READS).await;
    // kks has one other key, narrowed: it made this one.
    let (s, v) = call(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"one","role_descriptors":{{"r":{tenant_a}}}}}"#), Some("kks")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let its_maker = id_of(&v);
    let (single, single_auth) = old("s2", "kks", READS).await;
    unlimited(vec![wrong.clone(), single.clone()]).await;
    assert_eq!(reads(wrong_auth.clone()).await, "200 a-only,a2-only,b-only", "before: a key settled with no limit, beside a narrowed key of its person's");
    assert_eq!(settle_keys_made_by_keys(&c).await.unwrap(), Settled::default(), "the first settlement passes a settled key by");
    assert_eq!(resettle_keys_made_by_keys(&c).await.unwrap(), Settled { rebuilt: vec![single.clone()], invalidated: vec![wrong] }, "what was settled again");
    assert_eq!(reads(wrong_auth).await, "401 ", "the key whose maker can't be told, now");
    assert_eq!(reads(single_auth).await, "200 a-only,a2-only", "the key whose one possible maker is narrowed: limited as that maker");
    assert_eq!(record(&single).get(MADE_BY).and_then(Value::as_str), Some(its_maker.as_str()), "its maker, on record now");
    // Left as they were: the key of a user with no narrowed key, and the key that grants nothing.
    for (what, id) in [("no narrowed key of its person's", &harmless), ("it grants nothing", &nothing)] {
        let r = record(id);
        assert!(r.get("invalidated").and_then(Value::as_bool) == Some(false) && r.get(MADE_BY).is_none(), "a key settled with no limit, {what}: {}", r.to_json());
    }
    // Once per cluster: a key shaped so after the note is written is passed by.
    assert!(c.state().metadata.xpack.get(RESETTLED.0, RESETTLED.1).is_some(), "the cluster's note that it ran");
    let (after, after_auth) = old("r3", "kkr", READS).await;
    unlimited(vec![after]).await;
    assert_eq!(resettle_keys_made_by_keys(&c).await.unwrap(), Settled::default(), "a second run");
    assert_eq!(reads(after_auth).await, "200 a-only,a2-only,b-only", "and that key reads as before");

    // A key's key is its person's own, and lives no longer than the keys that made it (review
    // 5 of #2796, M1). Its person sees it in its own list.
    let (s, v) = call(&c, "GET", "/_security/api_key?owner=true", "", Some("kko")).await;
    let listed = v.to_json();
    assert!(s == 200 && [&k1_id, &k2_id, &kb_id, &kc_id].iter().all(|id| listed.contains(id.as_str())), "the owner's own keys, its keys' keys among them: {s} {listed}");
    // A job stored as a key's key runs as that key: its principal, as kept with the job.
    let as_stored = |auth: &Vec<(&'static str, String)>| authenticate(&c, auth[0].1.trim_start_matches("ApiKey ")).unwrap();
    let (k2_stored, kc_stored) = (as_stored(&k2), as_stored(&kc));
    assert!(search_es::xpack::internal::principal_problem(&c, &kc_stored).is_none(), "a job of a live key's key runs");
    // The owner invalidates the first key: every key it made stops, at any remove.
    let (s, v) = call(&c, "DELETE", "/_security/api_key", &format!(r#"{{"ids":["{k1_id}"],"owner":true}}"#), Some("kko")).await;
    assert!(s == 200 && v.to_json().contains(&k1_id), "the owner invalidates its key: {s} {}", v.to_json());
    for (what, auth) in [("the key itself", &k1), ("its key", &k2), ("its key's key", &kb), ("three keys deep", &kc)] {
        assert_eq!(reads(auth.clone()).await, "401 ", "{what}, after its maker is invalidated");
    }
    assert_eq!(call_with(&c, "POST", "/_security/api_key", r#"{"name":"after"}"#, &kb).await.0, 401, "a key of an invalidated key makes no key");
    for (what, stored) in [("its key", &k2_stored), ("three keys deep", &kc_stored)] {
        let why = search_es::xpack::internal::principal_problem(&c, stored).unwrap_or_default();
        assert!(why.contains("has been invalidated"), "a job stored as {what} no longer runs: [{why}]");
    }
    // And the owner invalidates what is left of them as its own.
    let (s, v) = call(&c, "DELETE", "/_security/api_key", r#"{"owner":true}"#, Some("kko")).await;
    let gone = v.to_json();
    assert!(s == 200 && [&k2_id, &kb_id, &kc_id].iter().all(|id| gone.contains(id.as_str())), "the owner invalidates its keys' keys: {s} {gone}");
    // A maker's expiry ends its keys as its invalidation does.
    let (s, v) = call(&c, "POST", "/_security/api_key", r#"{"name":"short"}"#, Some("kkp")).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (short_id, short) = (id_of(&v), key_of(&v));
    let (s, v) = call_with(&c, "POST", "/_security/api_key", r#"{"name":"of-short"}"#, &short).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let of_short = key_of(&v);
    assert_eq!(reads(of_short.clone()).await, "200 a-only,a2-only,b-only", "a key's key while its maker lives");
    c.update(move |st| {
        if let Some(Value::Obj(m)) = search_es::xpack::store::family_mut(st, KEYS).get_mut(&short_id) {
            m.insert("expiration".into(), 1.into());
        }
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(reads(of_short).await, "401 ", "a key's key once its maker has expired");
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

/// A search on a point in time reads under its reader's role as it is now, as Elasticsearch's
/// do: a role query or field restriction added after the point in time opened applies to its
/// next search, and a role that lost the index can't search it. Whoever holds its id searches
/// it, under their own role (neither reference keeps an owner for one; the fixtures
/// `security_read_parity` and `os_security_read_parity`), roll's per-index route within its
/// scope too, and closing it stays its opener's.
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
    let id = v.get("id").and_then(Value::as_str).unwrap().to_string();
    let search = format!(r#"{{"pit":{{"id":"{id}","keep_alive":"1h"}}}}"#);
    let (s, v) = call(&c, "POST", "/_search", &search, Some("r")).await;
    assert_eq!((s, hits(&v)), (200, 2), "{}", v.to_json());
    // Another reader, under its own role query and field security.
    for (m, u, b) in [
        ("PUT", "/_security/role/blue", r#"{"indices":[{"names":["p"],"privileges":["read"],"query":{"term":{"team":"blue"}},"field_security":{"grant":["team"]}}]}"#),
        ("PUT", "/_security/user/blue", r#"{"password":"blue-password-1","roles":["blue"]}"#),
    ] {
        assert!(call(&c, m, u, b, None).await.0 < 300, "{m} {u}");
    }
    let (s, v) = call(&c, "POST", "/_search", &search, Some("blue")).await;
    let text = v.to_json();
    assert!((s, hits(&v)) == (200, 1) && text.contains(r#""team":"blue""#) && !text.contains("secret-"), "another reader's search: {s} {text}");
    // roll's per-index route searches it too, when its scope holds the index: the scope is
    // what each search is authorized on.
    let (s, v) = call_scoped(&c, "POST", "/_search", &search, "p").await;
    assert_eq!((s, hits(&v)), (200, 2), "a scoped route's search of it: {}", v.to_json());
    let (s, v) = call_scoped(&c, "POST", "/_search", &search, "elsewhere").await;
    assert_eq!(s, 403, "a route scoped to another index: {}", v.to_json());
    let (s, v) = call(&c, "DELETE", "/_pit", &format!(r#"{{"id":"{id}"}}"#), Some("blue")).await;
    assert_eq!(s, 404, "closed by another reader: {}", v.to_json());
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

    // A link's key an API key made stops with the key that made it (review 5 of #2796, M1).
    let (s, v) = call(&c, "POST", "/_security/api_key", r#"{"name":"link-maker"}"#, None).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let (maker, by) = (v.get("id").and_then(Value::as_str).unwrap().to_string(), vec![("Authorization", format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap()))]);
    let (s, v) = call_with(&c, "POST", "/_security/cross_cluster/api_key", r#"{"name":"link-made","access":{"search":[{"names":["a*"]}]}}"#, &by).await;
    assert_eq!(s, 200, "a key makes a link's key: {}", v.to_json());
    let link = [
        ("Authorization", format!("ApiKey {}", v.get("encoded").and_then(Value::as_str).unwrap())),
        ("x-roll-remote-access", r#"{"cluster":"home","who":"user [x]","owner":"native:x","roles":[{"r0":{"cluster":[],"indices":[{"names":["a*"],"privileges":["read"]}]}}]}"#.to_string()),
    ];
    assert_eq!(call_with(&c, "POST", "/a1/_search", "{}", &link).await.0, 200, "the link's key while its maker lives");
    assert_eq!(call(&c, "DELETE", "/_security/api_key", &format!(r#"{{"ids":["{maker}"]}}"#), None).await.0, 200);
    assert_eq!(call_with(&c, "POST", "/a1/_search", "{}", &link).await.0, 401, "the link's key once its maker is invalidated");
}

/// Review 6 of #2796, H1 and H3: an aggregation that answers from `_source` reads the source
/// its reader may see. `significant_text` takes any path of it (`source_fields`), and
/// `top_hits` under `nested` cuts the nested object out of the root's source: neither hands
/// a reader a field its role hides. Elasticsearch 9.5.5 answers no buckets and the nested
/// source without the leaf.
#[tokio::test]
async fn an_aggregation_that_reads_the_source_reads_it_as_its_reader_may() {
    let c = Cluster::in_memory("fls-aggs").await;
    set_up(&c, &[
        ("PUT", "/fa", r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"docid":{"type":"keyword"},"title":{"type":"text"},"body":{"type":"text"},"secret":{"type":"keyword"},"secret_n":{"type":"long"},"items":{"type":"nested","properties":{"name":{"type":"keyword"},"price":{"type":"long"}}}}}}"#),
        ("PUT", "/fa/_doc/1?refresh=true", r#"{"docid":"v1","title":"apple pie","body":"plainone words","secret":"fieldcanary1","secret_n":42424201,"items":[{"name":"vitem","price":31337001}]}"#),
        ("PUT", "/fa/_doc/2?refresh=true", r#"{"docid":"v2","title":"apple tart","body":"plaintwo words","secret":"fieldcanary2","secret_n":42424202,"items":[{"name":"witem","price":31337002}]}"#),
        // An exception list, a grant list, and both under a role query.
        ("PUT", "/_security/role/far", r#"{"indices":[{"names":["fa"],"privileges":["read"],"field_security":{"grant":["*"],"except":["secret*","items.price"]}}]}"#),
        ("PUT", "/_security/role/fag", r#"{"indices":[{"names":["fa"],"privileges":["read"],"field_security":{"grant":["docid","title","items.name"]}}]}"#),
        ("PUT", "/_security/role/fad", r#"{"indices":[{"names":["fa"],"privileges":["read"],"query":{"term":{"docid":"v1"}},"field_security":{"grant":["*"],"except":["secret*","items.price"]}}]}"#),
        ("PUT", "/_security/user/far", r#"{"password":"far-password-1","roles":["far"]}"#),
        ("PUT", "/_security/user/fag", r#"{"password":"fag-password-1","roles":["fag"]}"#),
        ("PUT", "/_security/user/fad", r#"{"password":"fad-password-1","roles":["fad"]}"#),
    ])
    .await;
    const HIDDEN: [&str; 3] = ["fieldcanary", "424242", "31337"];
    let read = |body: &'static str, user: Option<&'static str>| {
        let c = &c;
        async move {
            let (s, v) = call(c, "POST", "/fa/_search", body, user).await;
            assert_eq!(s, 200, "{user:?} {body}: {}", v.to_json());
            v.to_json()
        }
    };
    // H1. The paths of `source_fields` are read per document: under a `terms` on a visible
    // key, each bucket would list its document's hidden values.
    let significant = r#"{"size":0,"aggs":{"d":{"terms":{"field":"docid"},"aggs":{"x":{"significant_text":{"field":"title","min_doc_count":1,"source_fields":["secret","secret_n","items.price","body"]}}}}}}"#;
    let whole = read(significant, None).await;
    assert!(HIDDEN.iter().all(|h| whole.contains(h)) && whole.contains("plainone"), "the operator's answer has every path's values: {whole}");
    let t = read(significant, Some("far")).await;
    assert!(!HIDDEN.iter().any(|h| t.contains(h)) && t.contains("plainone"), "under an exception list: the visible path's terms alone: {t}");
    for user in ["fag", "fad"] {
        let t = read(significant, Some(user)).await;
        assert!(!HIDDEN.iter().any(|h| t.contains(h)) && !t.contains("plaintwo"), "{user}: {t}");
    }

    // H3. A nested hit's source is its slice of the root's, as the reader may see the root.
    for hits in [
        r#"{"size":0,"aggs":{"x":{"nested":{"path":"items"},"aggs":{"h":{"top_hits":{"size":3}}}}}}"#,
        // The request's own source filter names the hidden leaf.
        r#"{"size":0,"aggs":{"x":{"nested":{"path":"items"},"aggs":{"h":{"top_hits":{"size":3,"_source":["items.name","items.price"]}}}}}}"#,
    ] {
        let whole = read(hits, None).await;
        assert!(whole.contains(r#""price":31337001"#) && whole.contains("witem"), "the operator's nested hits: {whole}");
        for (user, others) in [("far", true), ("fag", true), ("fad", false)] {
            let t = read(hits, Some(user)).await;
            assert!(t.contains(r#""name":"vitem""#) && !t.contains("31337") && !t.contains("price"), "{user}'s nested hits have no hidden leaf: {t}");
            assert_eq!(t.contains("witem"), others, "{user} reads the other document's items: {t}");
        }
    }
}

/// Review 6 of #2796, M1 to M3, L1 and L2: what a role's field security hides stays hidden
/// through a `flattened` field's keys, a field alias, an index filter and a mapped runtime
/// field's script. Each row is what Elasticsearch 9.5.5 answers (the review's runs).
#[tokio::test]
async fn a_hidden_field_stays_hidden_through_keys_aliases_filters_and_scripts() {
    let c = Cluster::in_memory("fls-r6").await;
    set_up(&c, &[
        (
            "PUT",
            "/fr6",
            r#"{"settings":{"number_of_shards":1},"mappings":{"runtime":{"rt_pub":{"type":"keyword","script":"if (doc['secret'].size() > 0) { emit(doc['secret'].value) }"}},"properties":{"@timestamp":{"type":"date"},"event":{"properties":{"category":{"type":"keyword"}}},"docid":{"type":"keyword"},"tag":{"type":"keyword"},"secret":{"type":"keyword","store":true},"secret_n":{"type":"long"},"secret_at":{"type":"date"},"flat":{"type":"flattened"},"pub_alias":{"type":"alias","path":"secret"},"pub_n":{"type":"alias","path":"secret_n"}}}}"#,
        ),
        ("PUT", "/fr6/_doc/1?refresh=true", r#"{"@timestamp":"2026-01-01T00:00:00Z","event":{"category":"process"},"docid":"v1","tag":"t1","secret":"fieldcanary1","secret_n":42424201,"secret_at":"2026-03-01","flat":{"k":"fieldcanaryflat","o":"open"}}"#),
        ("PUT", "/fr6/_doc/2?refresh=true", r#"{"@timestamp":"2026-01-02T00:00:00Z","event":{"category":"process"},"docid":"v2","tag":"t2","secret":"fieldcanary2","secret_n":42424202,"secret_at":"2026-03-02","flat":{"k":"other","o":"open"}}"#),
        // An exception on the hidden fields and on one key; an exception on every key.
        ("PUT", "/_security/role/r6x", r#"{"indices":[{"names":["fr6"],"privileges":["read"],"field_security":{"grant":["*"],"except":["secret*","flat.k"]}}]}"#),
        ("PUT", "/_security/role/r6s", r#"{"indices":[{"names":["fr6"],"privileges":["read"],"field_security":{"grant":["*"],"except":["flat.*"]}}]}"#),
        ("PUT", "/_security/user/r6x", r#"{"password":"r6x-password-1","roles":["r6x"]}"#),
        ("PUT", "/_security/user/r6s", r#"{"password":"r6s-password-1","roles":["r6s"]}"#),
    ])
    .await;
    const X: Option<&str> = Some("r6x");
    let total = |v: &Value| v.pointer(&["hits", "total", "value"]).and_then(Value::as_i64);
    let search = |body: &'static str, user: Option<&'static str>| {
        let c = &c;
        async move { call(c, "POST", "/fr6/_search", body, user).await }
    };

    // M1. A flattened field's key is hidden by an exception on it, by name or by pattern.
    let term_key = r#"{"query":{"term":{"flat.k":"fieldcanaryflat"}}}"#;
    let agg_key = r#"{"size":0,"aggs":{"x":{"terms":{"field":"flat.k"}}}}"#;
    assert_eq!(total(&search(term_key, None).await.1), Some(1), "the operator finds the key's value");
    assert!(search(agg_key, None).await.1.to_json().contains("fieldcanaryflat"));
    for user in ["r6x", "r6s"] {
        let (s, v) = search(term_key, Some(user)).await;
        assert_eq!((s, total(&v)), (200, Some(0)), "{user}: a term on a hidden key: {}", v.to_json());
        let (s, v) = search(agg_key, Some(user)).await;
        assert!(s == 200 && !v.to_json().contains("fieldcanaryflat"), "{user}: an aggregation on a hidden key: {s} {}", v.to_json());
    }
    let (s, v) = search(r#"{"query":{"term":{"flat.o":"open"}}}"#, X).await;
    assert_eq!((s, total(&v)), (200, Some(2)), "a key the exception doesn't name: {}", v.to_json());

    // M3. `_terms_enum` through an alias of a hidden field lists nothing.
    let enumerate = |body: &'static str, user: Option<&'static str>| {
        let c = &c;
        async move {
            let (s, v) = call(c, "POST", "/fr6/_terms_enum", body, user).await;
            assert_eq!(s, 200, "{user:?} {body}: {}", v.to_json());
            v.get("terms").map(Value::to_json).unwrap_or_default()
        }
    };
    assert!(enumerate(r#"{"field":"pub_alias"}"#, None).await.contains("fieldcanary1"), "the operator's terms through the alias");
    assert_eq!(enumerate(r#"{"field":"pub_alias"}"#, X).await, "[]", "an alias of a hidden field");
    assert_eq!(enumerate(r#"{"field":"tag"}"#, X).await, r#"["t1","t2"]"#, "a visible field's terms");

    // M2. An index filter on a hidden field answers the same wherever the field's values
    // end: nothing is rewritten on them. As Elasticsearch 9.5.5 answers: a range on a hidden
    // date matches no index, one on a hidden number every index. (The operator's answer
    // follows a date's bounds; a number's decide for nobody.)
    let inside = r#"{"index_filter":{"range":{"secret_at":{"gte":"2026-03-02"}}}}"#;
    let past = r#"{"index_filter":{"range":{"secret_at":{"gte":"2026-03-03"}}}}"#;
    let listed = |body: &'static str, user: Option<&'static str>| {
        let c = &c;
        async move {
            let (s, v) = call(c, "POST", "/fr6/_field_caps?fields=tag", body, user).await;
            assert_eq!(s, 200, "{user:?} {body}: {}", v.to_json());
            v.get("indices").map(Value::to_json).unwrap_or_default()
        }
    };
    assert_eq!((listed(inside, None).await, listed(past, None).await), (r#"["fr6"]"#.to_string(), "[]".to_string()), "the operator's index filter");
    assert_eq!((listed(inside, X).await, listed(past, X).await), ("[]".to_string(), "[]".to_string()), "field caps: the same inside and past a hidden date's values");
    for number in [r#"{"index_filter":{"range":{"secret_n":{"gte":42424202}}}}"#, r#"{"index_filter":{"range":{"secret_n":{"gte":42424203}}}}"#] {
        assert_eq!((listed(number, None).await, listed(number, X).await), (r#"["fr6"]"#.to_string(), r#"["fr6"]"#.to_string()), "field caps on a number: {number}");
    }
    let enum_inside = r#"{"field":"tag","index_filter":{"range":{"secret_at":{"gte":"2026-03-02"}}}}"#;
    let enum_past = r#"{"field":"tag","index_filter":{"range":{"secret_at":{"gte":"2026-03-03"}}}}"#;
    assert_ne!(enumerate(enum_inside, None).await, enumerate(enum_past, None).await, "the operator's terms follow the bounds");
    assert_eq!(enumerate(enum_inside, X).await, enumerate(enum_past, X).await, "_terms_enum: the same inside and past");

    // L2. An alias of a hidden field has no capabilities and is no column.
    let (s, v) = call(&c, "GET", "/fr6/_field_caps?fields=pub_alias,pub_n,rt_pub,tag", "", X).await;
    let mut fields: Vec<String> = v.get("fields").and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default();
    fields.sort();
    assert!(s == 200 && fields == ["rt_pub", "tag"], "field caps under an exception: {s} {}", v.to_json());
    for (what, uri, body) in [
        ("ES|QL", "/_query", r#"{"query":"FROM fr6 | KEEP pub_alias"}"#),
        ("SQL", "/_sql", r#"{"query":"SELECT pub_alias FROM fr6"}"#),
        ("EQL", "/fr6/_eql/search", r#"{"query":"process where pub_alias == \"fieldcanary1\""}"#),
    ] {
        let (s, v) = call(&c, "POST", uri, body, X).await;
        assert!(s == 400 && v.to_json().contains("Unknown column [pub_alias]"), "{what}: {s} {}", v.to_json());
        assert!(call(&c, "POST", uri, body, None).await.0 == 200, "{what}: the operator's column");
    }

    // L1. To a script a hidden field is mapped and no document has a value of it: a mapped
    // runtime field over one has no value, and the rest of the request answers.
    assert_eq!(total(&search(r#"{"query":{"term":{"rt_pub":"fieldcanary1"}}}"#, None).await.1), Some(1), "the operator's runtime field");
    for (body, hits) in [
        (r#"{"query":{"term":{"rt_pub":"fieldcanary1"}}}"#, 0),
        (r#"{"query":{"exists":{"field":"rt_pub"}}}"#, 0),
        (r#"{"_source":false,"fields":["*"]}"#, 2),
        (r#"{"size":0,"aggs":{"x":{"terms":{"field":"rt_pub"}}}}"#, 2),
        (r#"{"query":{"script":{"script":"doc['secret'].size() > 0"}}}"#, 0),
        (r#"{"query":{"script":{"script":"doc.containsKey('secret')"}}}"#, 2),
        (r#"{"_source":false,"script_fields":{"x":{"script":"doc['secret'].size()"}}}"#, 2),
        (r#"{"_source":false,"script_fields":{"x":{"script":"params._fields['secret'].value"}}}"#, 2),
    ] {
        let (s, v) = search(body, X).await;
        let t = v.to_json();
        assert!(s == 200 && total(&v) == Some(hits) && !t.contains("fieldcanary"), "{body}: {s} {t}");
    }
    for (script, value) in [("doc['secret'].size()", "[0]"), ("params._fields['secret'].value", "[null]"), ("doc.containsKey('secret')", "[true]")] {
        let (s, v) = call(&c, "POST", "/fr6/_search", &format!(r#"{{"size":1,"_source":false,"script_fields":{{"x":{{"script":"{script}"}}}}}}"#), X).await;
        assert!(s == 200 && v.to_json().contains(&format!(r#""x":{value}"#)), "{script}: {s} {}", v.to_json());
    }
    // Its one value is asked for where there is none: Elasticsearch's 400, never a value.
    let (s, v) = search(r#"{"_source":false,"script_fields":{"x":{"script":"doc['secret'].value"}}}"#, X).await;
    assert!(s == 400 && v.to_json().contains("A document doesn't have a value for a field!"), "{s} {}", v.to_json());
    let (s, v) = call(&c, "POST", "/_query", r#"{"query":"FROM fr6 | KEEP rt_pub, docid | SORT docid"}"#, X).await;
    assert!(s == 200 && !v.to_json().contains("fieldcanary") && v.to_json().contains(r#"[null,"v1"]"#), "ES|QL over the runtime field: {s} {}", v.to_json());

    // The same in an aggregation's script, and through an alias of the hidden field,
    // whatever the alias's own name (review 7 of #2796, L2: 9.5.5 answers the empty value).
    for (body, want) in [
        (r#"{"size":0,"aggs":{"x":{"terms":{"script":"doc['secret'].size()"}}}}"#, r#""doc_count":2"#),
        (r#"{"size":0,"aggs":{"x":{"scripted_metric":{"init_script":"state.n = 0","map_script":"state.n += doc['secret'].size()","combine_script":"return state.n","reduce_script":"int t = 0; for (s in states) { t += s } return t"}}}}"#, r#""value":0"#),
        (r#"{"size":0,"aggs":{"x":{"terms":{"script":"doc['pub_alias'].size()"}}}}"#, r#""doc_count":2"#),
        (r#"{"size":1,"_source":false,"script_fields":{"x":{"script":"doc['pub_alias'].size()"}}}"#, r#""x":[0]"#),
        (r#"{"size":1,"_source":false,"script_fields":{"x":{"script":"doc['pub_n'].size()"}}}"#, r#""x":[0]"#),
        (r#"{"size":1,"_source":false,"script_fields":{"x":{"script":"doc.containsKey('pub_alias')"}}}"#, r#""x":[true]"#),
    ] {
        let (s, v) = search(body, X).await;
        let t = v.to_json();
        assert!(s == 200 && t.contains(want) && !t.contains("fieldcanary") && !t.contains("424242"), "{body}: {s} {t}");
    }
    let (s, v) = search(r#"{"size":1,"_source":false,"script_fields":{"x":{"script":"doc['pub_alias'].size()"}}}"#, None).await;
    assert!(s == 200 && v.to_json().contains(r#""x":[1]"#), "the operator's script through the alias: {s} {}", v.to_json());
}

/// A linked cluster for [`a_search_over_a_linked_remote_reads_its_queries_documents_here`]:
/// its requests go to `far` in process as its operator, and their bodies are kept.
struct Far {
    cluster: Cluster,
    bodies: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl search_es::remote::links::Links for Far {
    fn target(&self, _address: &str) -> Option<String> {
        Some("far".into())
    }

    async fn may_link(&self, _local: &str, _target: &str) -> bool {
        true
    }

    async fn has_credentials(&self, _local: &str, _alias: &str) -> bool {
        true
    }

    async fn send(&self, _local: &str, _alias: &str, _target: &str, mut req: EsRequest) -> Result<search_es::rest::EsResponse, search_es::error::EsError> {
        self.bodies.lock().unwrap().push(String::from_utf8_lossy(&req.body).into_owned());
        req.headers.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("x-roll-"));
        Ok(search_es::handle(&self.cluster, req).await)
    }
}

/// Review 7 of #2796, L1: the documents a query names (a terms lookup, a `percolate` of a
/// stored document, an `indexed_shape`) are the coordinating cluster's, read here as the
/// request's reader before any cluster searches, as on Elasticsearch 9.5.5. A linked remote
/// is sent the values, never the name: it would resolve it against its own indices.
#[tokio::test]
async fn a_search_over_a_linked_remote_reads_its_queries_documents_here() {
    let far = Cluster::in_memory("far").await;
    set_up(&far, &[
        ("PUT", "/rd", r#"{"mappings":{"properties":{"tag":{"type":"keyword"},"loc":{"type":"geo_point"}}}}"#),
        ("PUT", "/rd/_doc/v1?refresh=true", r#"{"tag":"t1","loc":{"lat":10,"lon":10}}"#),
        ("PUT", "/rd/_doc/v2?refresh=true", r#"{"tag":"t2","loc":{"lat":50,"lon":50}}"#),
        // The remote's own document of the same name says otherwise.
        ("PUT", "/lk/_doc/l1?refresh=true", r#"{"vals":["t2"],"shape":{"type":"point","coordinates":[50,50]}}"#),
        ("PUT", "/pq", r#"{"mappings":{"properties":{"q":{"type":"percolator"},"msg":{"type":"text"}}}}"#),
        ("PUT", "/pq/_doc/q1?refresh=true", r#"{"q":{"match":{"msg":"alpha"}}}"#),
        ("PUT", "/docs/_doc/d1?refresh=true", r#"{"msg":"omega"}"#),
    ])
    .await;
    let link = std::sync::Arc::new(Far { cluster: far, bodies: Default::default() });
    let mut cfg = search_es::ClusterConfig::new("near");
    cfg.unsealed_secrets = true;
    cfg.links = Some(link.clone());
    let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    set_up(&c, &[
        ("PUT", "/_cluster/settings", r#"{"persistent":{"cluster.remote.far.seeds":["far"],"cluster.remote.far.skip_unavailable":false}}"#),
        ("PUT", "/lk", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"vals":{"type":"keyword"},"shape":{"type":"geo_shape"}}}}"#),
        ("PUT", "/lk/_doc/l1?refresh=true", r#"{"tenant":"a","vals":["t1"],"shape":{"type":"point","coordinates":[10,10]}}"#),
        ("PUT", "/lk/_doc/l2?refresh=true", r#"{"tenant":"b","vals":["t2"]}"#),
        ("PUT", "/docs/_doc/d1?refresh=true", r#"{"msg":"alpha"}"#),
        // A reader under a role query, one under field security, one with no read of the lookup index.
        ("PUT", "/_security/role/lkd", r#"{"indices":[{"names":["lk"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}],"remote_indices":[{"clusters":["far"],"names":["*"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/role/lkf", r#"{"indices":[{"names":["lk"],"privileges":["read"],"field_security":{"grant":["*"],"except":["vals"]}}],"remote_indices":[{"clusters":["far"],"names":["*"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/role/lkn", r#"{"remote_indices":[{"clusters":["far"],"names":["*"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/user/lkd", r#"{"password":"lkd-password-1","roles":["lkd"]}"#),
        ("PUT", "/_security/user/lkf", r#"{"password":"lkf-password-1","roles":["lkf"]}"#),
        ("PUT", "/_security/user/lkn", r#"{"password":"lkn-password-1","roles":["lkn"]}"#),
    ])
    .await;
    let ids = |v: &Value| -> Vec<String> { v.pointer(&["hits", "hits"]).and_then(Value::as_array).map(|h| h.iter().filter_map(|x| x.get("_id").and_then(Value::as_str).map(str::to_string)).collect()).unwrap_or_default() };
    let sent = || link.bodies.lock().unwrap().last().cloned().unwrap_or_default();
    let terms = |id: &str| format!(r#"{{"query":{{"terms":{{"tag":{{"index":"lk","id":"{id}","path":"vals"}}}}}}}}"#);

    // A terms lookup: this cluster's `lk/l1` (t1), not the remote's (t2).
    let (s, v) = call(&c, "POST", "/far:rd/_search", &terms("l1"), None).await;
    assert_eq!((s, ids(&v)), (200, vec!["v1".to_string()]), "{}", v.to_json());
    assert!(sent().contains(r#""tag":["t1"]"#) && !sent().contains(r#""index":"lk""#), "what the remote was sent: {}", sent());
    // A stored document to percolate: this cluster's `docs/d1` (alpha), not the remote's (omega).
    let (s, v) = call(&c, "POST", "/far:pq/_search", r#"{"query":{"percolate":{"field":"q","index":"docs","id":"d1"}}}"#, None).await;
    assert_eq!((s, ids(&v)), (200, vec!["q1".to_string()]), "{}", v.to_json());
    assert!(sent().contains(r#""document":{"msg":"alpha"}"#) && !sent().contains(r#""id":"d1""#), "what the remote was sent: {}", sent());
    // An indexed shape: this cluster's point (10, 10), not the remote's (50, 50).
    let (s, v) = call(&c, "POST", "/far:rd/_search", r#"{"query":{"geo_shape":{"loc":{"indexed_shape":{"index":"lk","id":"l1","path":"shape"},"relation":"intersects"}}}}"#, None).await;
    assert_eq!((s, ids(&v)), (200, vec!["v1".to_string()]), "{}", v.to_json());
    assert!(!sent().contains("indexed_shape"), "what the remote was sent: {}", sent());
    // In a scroll's first page too.
    let (s, v) = call(&c, "POST", "/far:rd/_search?scroll=1m", &terms("l1"), None).await;
    assert_eq!((s, ids(&v)), (200, vec!["v1".to_string()]), "a scroll: {}", v.to_json());
    // And in a search of a point in time over the remote.
    let (s, v) = call(&c, "POST", "/far:rd/_pit?keep_alive=1m", "", None).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let pit = v.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    let (s, v) = call(&c, "POST", "/_search", &format!(r#"{{"pit":{{"id":"{pit}"}},"query":{{"terms":{{"tag":{{"index":"lk","id":"l1","path":"vals"}}}}}}}}"#), None).await;
    assert_eq!((s, ids(&v)), (200, vec!["v1".to_string()]), "a point in time: {}", v.to_json());
    assert!(sent().contains(r#""tag":["t1"]"#), "what the remote was sent: {}", sent());

    // What isn't here is Elasticsearch's 404, whatever the remote holds, and nothing is sent.
    let before = link.bodies.lock().unwrap().len();
    let (s, v) = call(&c, "POST", "/far:rd/_search", r#"{"query":{"terms":{"tag":{"index":"only-far","id":"l1","path":"vals"}}}}"#, None).await;
    assert!(s == 404 && v.to_json().contains("no such index [only-far]"), "{s} {}", v.to_json());
    let (s, v) = call(&c, "POST", "/far:pq/_search", r#"{"query":{"percolate":{"field":"q","index":"docs","id":"zz"}}}"#, None).await;
    assert!(s == 404 && v.to_json().contains("indexed document [docs/zz] couldn't be found"), "{s} {}", v.to_json());
    assert_eq!(link.bodies.lock().unwrap().len(), before, "nothing was sent for a lookup that failed here");

    // Read as the request's reader: a document its role query hides gives no value, a path its
    // field security hides gives none, and a reader with no read of the lookup index is refused.
    let (s, v) = call(&c, "POST", "/far:rd/_search", &terms("l1"), Some("lkd")).await;
    assert_eq!((s, ids(&v)), (200, vec!["v1".to_string()]), "a lookup document the reader reads: {}", v.to_json());
    for (user, id) in [("lkd", "l2"), ("lkf", "l1")] {
        let (s, v) = call(&c, "POST", "/far:rd/_search", &terms(id), Some(user)).await;
        assert_eq!((s, ids(&v)), (200, Vec::<String>::new()), "{user}, {id}: {}", v.to_json());
        assert!(sent().contains(r#""tag":[]"#), "{user}: what the remote was sent: {}", sent());
    }
    let (s, v) = call(&c, "POST", "/far:rd/_search", &terms("l1"), Some("lkn")).await;
    assert_eq!(s, 403, "a reader with no read of the lookup index: {}", v.to_json());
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
    // An exception is a field's own path, as on 9.5.5: `except: ["o"]` names no leaf, so
    // what is under the object stays readable and searchable. (An OpenSearch role's `~o`
    // hides everything under it: `os_security_dls.json`.)
    set_up(&c, &[
        ("PUT", "/_security/role/exact", r#"{"indices":[{"names":["a1"],"privileges":["read"],"field_security":{"grant":["*"],"except":["o"]}}]}"#),
        ("PUT", "/_security/user/exact", r#"{"password":"exact-password-1","roles":["exact"]}"#),
    ])
    .await;
    for (m, u, b) in [("GET", "/a1/_doc/1", ""), ("POST", "/a1/_search", r#"{"query":{"term":{"o.s1.keyword":"hidden-three"}}}"#)] {
        let (s, v) = call(&c, m, u, b, Some("exact")).await;
        let text = v.to_json();
        assert!(s == 200 && text.contains("hidden-three") && text.contains("shown"), "an exception on an object's name, {m} {u}: {s} {text}");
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

/// Where OpenSearch Security 3.9.0 reads past a `dls`, roll's OpenSearch dialect doesn't
/// (docs/search/compatibility.md, "Stricter than OpenSearch on purpose"). There a `global`
/// aggregation answers the hidden documents themselves (`global` > `top_hits` prints their
/// `_source`, `global` > `terms` their values), and a term or a phrase suggester suggests the
/// words only they hold. Here each stays inside what the reader's `dls` shows.
#[tokio::test]
async fn the_opensearch_dialect_stays_inside_dls_where_opensearch_reads_past_it() {
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("osdls") };
    let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let setup = [
        ("PUT", "/t", r#"{"mappings":{"properties":{"tenant":{"type":"keyword"},"note":{"type":"keyword"},"body":{"type":"text"}}}}"#),
        ("PUT", "/t/_doc/a?refresh=true", r#"{"tenant":"a","note":"a-only","body":"quiet harbor"}"#),
        ("PUT", "/t/_doc/b?refresh=true", r#"{"tenant":"b","note":"b-only","body":"quiet pelican"}"#),
        ("PUT", "/_plugins/_security/api/roles/osd", r#"{"cluster_permissions":["cluster_composite_ops_ro"],"index_permissions":[{"index_patterns":["t"],"dls":"{\"term\":{\"tenant\":\"a\"}}","allowed_actions":["read"]}]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/u", r#"{"password":"Osd-pass-1234!"}"#),
        ("PUT", "/_plugins/_security/api/rolesmapping/osd", r#"{"users":["u"]}"#),
    ];
    for (m, u, b) in setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let auth = Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("u:Osd-pass-1234!")));
    let global = r#"{"size":0,"aggs":{"all":{"global":{},"aggs":{"n":{"terms":{"field":"note"}},"top":{"top_hits":{"size":5}}}}}}"#;
    let term = r#"{"size":0,"suggest":{"t":{"text":"pelicam","term":{"field":"body","suggest_mode":"always"}}}}"#;
    let phrase = r#"{"size":0,"suggest":{"p":{"text":"quiet pelicam","phrase":{"field":"body"}}}}"#;
    // The canaries work: a reader of every document gets b's note and b's word.
    for (what, body, canary) in [("global", global, "b-only"), ("a term suggester", term, "pelican")] {
        let (s, v) = call(&c, "POST", "/t/_search", body, None).await;
        assert!(s == 200 && v.to_json().contains(canary), "{what}, a reader of every document: {s} {}", v.to_json());
    }
    for (what, body, canary) in [("global", global, "b-only"), ("a term suggester", term, "pelican"), ("a phrase suggester", phrase, "pelican")] {
        let (s, v) = call_as(&c, "POST", "/t/_search", body, auth.clone()).await;
        assert!(s < 500 && !v.to_json().contains(canary), "{what}, under dls: {s} {}", v.to_json());
    }
    let (s, v) = call_as(&c, "POST", "/t/_search", global, auth).await;
    assert!(s == 200 && v.to_json().contains("a-only"), "global under dls still answers what the reader sees: {s} {}", v.to_json());
}

/// A field OpenSearch Security masks answers its hash wherever its value is read, and the
/// hash is the one `_source` prints: `fields`, doc value fields, a sort, `terms`, `composite`,
/// a script's `doc[...]`, term vectors and PPL. A multi-field of a masked field is masked
/// with it (OpenSearch 3.9.0 answers `name.kw` in clear), and so is one an include list shows
/// through a masked field. No query matches a masked field by its clear value.
///
/// The walk: one document whose every masked value holds a canary, read through every
/// consumer; the canary is in no answer's bytes.
#[tokio::test]
async fn a_masked_field_never_answers_its_clear_value() {
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("osmask") };
    let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    const CANARY: &str = "zqxcanary";
    let masked = r#"["pii","name","tags","email","txt","sha::SHA-512","rx::/[a-z]/::#","meta._secret","num","flag","flat.secret"]"#;
    let access = r#""allowed_actions":["read","indices:admin/mappings/get","indices:monitor/settings/get"]"#;
    let cluster_permissions = r#""cluster_permissions":["cluster_composite_ops_ro","cluster:admin/opensearch/ppl","cluster:admin/opensearch/sql"]"#;
    let setup = [
        (
            "PUT",
            "/m".to_string(),
            r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"docid":{"type":"keyword"},"pii":{"type":"keyword","copy_to":"all"},"all":{"type":"text","store":true,"fields":{"kw":{"type":"keyword","store":true}}},"kwn":{"type":"keyword"},"name":{"type":"text","store":true,"fields":{"kw":{"type":"keyword","store":true}}},"meta":{"properties":{"_secret":{"type":"keyword"}}},"num":{"type":"long","store":true},"flag":{"type":"boolean","store":true},"flat":{"type":"flat_object"},"tags":{"type":"keyword"},"email":{"type":"text","fields":{"keyword":{"type":"keyword"}}},"txt":{"type":"text","term_vector":"with_positions_offsets","store":true},"sha":{"type":"keyword"},"rx":{"type":"keyword"},"sugg":{"type":"completion"}}}}"#.to_string(),
        ),
        ("PUT", "/m/_doc/1?refresh=true".to_string(), r#"{"docid":"d1","pii":"zqxcanarypii","name":"Zqxcanary Person","tags":["zqxcanarytwo","zqxcanaryone"],"email":"zqxcanary@example.com","txt":"zqxcanary words here","sha":"zqxcanarysha","rx":"zqxcanaryrx","meta":{"_secret":"zqxcanarymeta"},"num":"4242421","flag":"true","flat":{"secret":"zqxcanaryflat","open":"open1"}}"#.to_string()),
        ("PUT", "/m/_doc/2?refresh=true".to_string(), r#"{"docid":"d2","pii":"zqxcanaryother","name":"Zqxcanary Other","tags":["zqxcanarythree"],"email":"zqxcanary2@example.com","txt":"zqxcanary more words","sha":"zqxcanarysha2","rx":"zqxcanaryry","meta":{"_secret":"zqxcanarymeta2"}}"#.to_string()),
        ("PUT", "/_plugins/_security/api/roles/mk".to_string(), format!(r#"{{{cluster_permissions},"index_permissions":[{{"index_patterns":["m"],"masked_fields":{masked},{access}}}]}}"#)),
        // An include list that shows `email.keyword` only through the masked `email`.
        ("PUT", "/_plugins/_security/api/roles/inc".to_string(), format!(r#"{{{cluster_permissions},"index_permissions":[{{"index_patterns":["m"],"fls":["docid","email"],"masked_fields":["email"],{access}}}]}}"#)),
        ("PUT", "/_plugins/_security/api/internalusers/mk".to_string(), r#"{"password":"Mask-pass-1234!","opendistro_security_roles":["mk"]}"#.to_string()),
        ("PUT", "/_plugins/_security/api/internalusers/inc".to_string(), r#"{"password":"Mask-pass-1234!","opendistro_security_roles":["inc"]}"#.to_string()),
    ];
    for (m, u, b) in &setup {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    let auth = |user: &str| Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:Mask-pass-1234!"))));
    let mk = auth("mk");
    // What `_source` prints is the hash every other reader must answer.
    let (s, v) = call_as(&c, "POST", "/m/_search", r#"{"size":1,"sort":[{"docid":"asc"}]}"#, mk.clone()).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let printed = |v: &Value, field: &str| v.pointer(&["hits", "hits"]).and_then(Value::as_array).and_then(|h| h.first()).and_then(|h| h.pointer(&["_source", field])).cloned().unwrap_or(Value::Null);
    let hash = |field: &str| printed(&v, field).as_str().map(str::to_string).unwrap_or_default();
    let (pii, name, email, txt, num) = (hash("pii"), hash("name"), hash("email"), hash("txt"), hash("num"));
    // A field whose name starts with an underscore under an object is a field like any other.
    let secret = printed(&v, "meta").get("_secret").and_then(Value::as_str).map(str::to_string).unwrap_or_default();
    assert!([&pii, &name, &email, &txt, &secret, &num].iter().all(|h| h.len() == 64) && pii != name, "the hashes _source prints: {}", v.to_json());
    let tags: Vec<String> = printed(&v, "tags").as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    assert_eq!(tags.len(), 2, "{}", v.to_json());

    // Every consumer, with what its answer must hold (never the canary).
    let all = r#"["*"]"#;
    let s = |q: &str| format!(r#"{{"query":"{q}"}}"#);
    let walk: Vec<(&str, &str, String, u16, Vec<&String>)> = vec![
        ("POST", "/m/_search", r#"{"sort":[{"docid":"asc"}]}"#.into(), 200, vec![&pii, &name, &email]),
        ("GET", "/m/_doc/1", String::new(), 200, vec![&pii]),
        ("GET", "/m/_source/1", String::new(), 200, vec![&pii]),
        ("POST", "/m/_mget", r#"{"ids":["1","2"]}"#.into(), 200, vec![&pii]),
        ("POST", "/m/_search", format!(r#"{{"_source":false,"fields":{all}}}"#), 200, vec![&pii, &name, &email]),
        ("POST", "/m/_search", r#"{"_source":false,"fields":["pii","name","name.kw","email","email.keyword","tags","txt","sha","rx"]}"#.into(), 200, vec![&pii, &name, &email]),
        ("POST", "/m/_search", r#"{"_source":false,"docvalue_fields":["pii","name.kw","email.keyword","tags","sha","rx"]}"#.into(), 200, vec![&pii, &name, &email, &tags[0], &tags[1]]),
        // A `copy_to` target of a masked field holds its clear values under another name.
        ("POST", "/m/_search", r#"{"_source":false,"docvalue_fields":["all.kw"],"fields":["all","all.kw"],"aggs":{"a":{"terms":{"field":"all.kw"}}},"script_fields":{"a":{"script":"doc.containsKey('all.kw') && doc['all.kw'].size() > 0 ? doc['all.kw'].value : ''"}}}"#.into(), 200, vec![]),
        ("POST", "/m/_termvectors/1", r#"{"fields":["all","all.kw"]}"#.into(), 200, vec![]),
        ("POST", "/m/_search", r#"{"_source":false,"stored_fields":["txt","pii"]}"#.into(), 200, vec![]),
        // A get's stored fields, as a search's: nothing of a masked field (a stored number
        // or boolean is no value `_source` prints), nor of a stored multi-field or `copy_to`
        // target of one (the clear value under a name no rule names).
        ("GET", "/m/_doc/1?stored_fields=name,name.kw,all,all.kw,pii,txt,num,flag", String::new(), 200, vec![]),
        ("GET", "/m/_doc/1?stored_fields=*", String::new(), 200, vec![]),
        ("POST", "/m/_mget?stored_fields=name,name.kw,all,all.kw,txt,num,flag", r#"{"ids":["1","2"]}"#.into(), 200, vec![]),
        ("POST", "/m/_mget", r#"{"docs":[{"_id":"1","stored_fields":["num","flag","name.kw"]}]}"#.into(), 200, vec![]),
        // One masked field, one hash: an unmapped value in `fields` is the one `_source` prints.
        ("POST", "/m/_search", r#"{"_source":false,"query":{"term":{"docid":"d1"}},"fields":[{"field":"*","include_unmapped":true}]}"#.into(), 200, vec![&pii, &num]),
        // A `flat_object` whose key is masked: nothing of it through the field's root.
        ("POST", "/m/_search", r#"{"size":0,"suggest":{"a":{"text":"zqxcanarzflat","term":{"field":"flat","suggest_mode":"always"}}}}"#.into(), 200, vec![]),
        ("POST", "/m/_search", r#"{"_source":false,"script_fields":{"a":{"script":"doc.containsKey('flat') && doc['flat'].size() > 0 ? doc['flat'] : 'none'"}}}"#.into(), 200, vec![]),
        // The same reads through the other ways a search is sent.
        ("POST", "/m/_msearch", "{}\n{\"sort\":[{\"docid\":\"asc\"}],\"_source\":false,\"docvalue_fields\":[\"pii\"],\"stored_fields\":[\"num\",\"name.kw\"]}\n".into(), 200, vec![&pii]),
        ("POST", "/m/_search?scroll=1m", r#"{"size":1,"sort":[{"docid":"asc"}],"_source":false,"docvalue_fields":["pii","name.kw"]}"#.into(), 200, vec![&pii, &name]),
        ("POST", "/m/_search/template", r#"{"source":{"sort":[{"docid":"asc"}],"_source":false,"docvalue_fields":["pii"],"query":{"match_all":{}}},"params":{}}"#.into(), 200, vec![&pii]),
        ("POST", "/m/_search", r#"{"_source":false,"stored_fields":["name","name.kw","all","all.kw"],"aggs":{"t":{"top_hits":{"_source":false,"stored_fields":["name.kw","all.kw"]}}}}"#.into(), 200, vec![]),
        // `meta._secret` is its own path, never an internal sub-field of `meta`.
        ("POST", "/m/_search", r#"{"_source":false,"fields":["meta.*"],"docvalue_fields":["meta._secret"],"sort":[{"meta._secret":"asc"}],"aggs":{"a":{"terms":{"field":"meta._secret"}},"t":{"top_hits":{"size":1,"_source":false,"docvalue_fields":["meta._secret"]}}},"script_fields":{"a":{"script":"doc['meta._secret'].value"}}}"#.into(), 200, vec![&secret]),
        ("POST", "/m/_termvectors/1", r#"{"fields":["meta._secret"],"term_statistics":true}"#.into(), 200, vec![&secret]),
        ("POST", "/m/_termvectors", r#"{"doc":{"meta":{"_secret":"zqxcanarymeta"}},"fields":["meta._secret"],"term_statistics":true}"#.into(), 200, vec![]),
        ("POST", "/m/_search", r#"{"_source":false,"collapse":{"field":"meta._secret"}}"#.into(), 400, vec![]),
        ("POST", "/m/_search", r#"{"size":0,"suggest":{"s":{"text":"zqxcanarxmeta","term":{"field":"meta._secret","suggest_mode":"always"}}}}"#.into(), 200, vec![]),
        ("POST", "/_plugins/_ppl", s("source=m | sort docid | fields meta._secret"), 200, vec![&secret]),
        ("POST", "/m/_search", r#"{"_source":false,"sort":[{"pii":"asc"}]}"#.into(), 200, vec![&pii]),
        ("POST", "/m/_search", r#"{"_source":false,"sort":[{"name.kw":"desc"},{"email.keyword":"asc"},{"tags":"asc"}]}"#.into(), 200, vec![&name, &email]),
        ("POST", "/m/_search", r#"{"_source":false,"sort":[{"name":"asc"}]}"#.into(), 400, vec![]),
        ("POST", "/m/_search", r#"{"_source":false,"collapse":{"field":"pii"}}"#.into(), 400, vec![]),
        ("POST", "/m/_search", r#"{"_source":false,"collapse":{"field":"name.kw"}}"#.into(), 400, vec![]),
        ("POST", "/m/_search", r#"{"size":0,"aggs":{"p":{"terms":{"field":"pii"}},"n":{"terms":{"field":"name.kw"}},"e":{"terms":{"field":"email.keyword"}},"t":{"terms":{"field":"tags"}},"x":{"terms":{"field":"txt"}}}}"#.into(), 200, vec![&pii, &name, &email, &tags[0], &tags[1]]),
        ("POST", "/m/_search", r#"{"size":0,"aggs":{"c":{"composite":{"sources":[{"p":{"terms":{"field":"pii"}}},{"n":{"terms":{"field":"name.kw"}}}]}}}}"#.into(), 200, vec![&pii, &name]),
        ("POST", "/m/_search", r#"{"size":0,"aggs":{"c":{"cardinality":{"field":"pii"}},"r":{"rare_terms":{"field":"pii"}},"s":{"significant_terms":{"field":"pii","min_doc_count":1}},"st":{"significant_text":{"field":"txt","min_doc_count":1}},"m":{"multi_terms":{"terms":[{"field":"pii"},{"field":"name.kw"}]}},"top":{"top_hits":{"size":2,"sort":[{"pii":"asc"}]}}}}"#.into(), 200, vec![&pii]),
        ("POST", "/m/_search", r#"{"size":0,"aggs":{"t":{"terms":{"script":"doc['pii'].value"}},"u":{"terms":{"script":"doc['name.kw'].value"}}}}"#.into(), 200, vec![&pii, &name]),
        ("POST", "/m/_search", r#"{"_source":false,"script_fields":{"a":{"script":"doc['pii'].value"},"b":{"script":"doc['name.kw'].value"},"c":{"script":"doc['email.keyword'].value"},"d":{"script":"doc['tags']"},"e":{"script":"params._source"}}}"#.into(), 200, vec![&pii, &name, &email, &tags[0]]),
        ("POST", "/m/_search", r#"{"_source":false,"script_fields":{"a":{"script":"doc['txt'].size() == 0 ? '' : doc['txt'].value"}}}"#.into(), 200, vec![]),
        ("POST", "/m/_search", r#"{"_source":false,"script_fields":{"a":{"script":"doc['name'].size() == 0 ? '' : doc['name'].value"}}}"#.into(), 200, vec![]),
        ("POST", "/m/_search", r#"{"_source":false,"sort":{"_script":{"type":"string","script":"doc['pii'].value"}}}"#.into(), 200, vec![&pii]),
        ("POST", "/m/_search", r#"{"_source":false,"query":{"term":{"docid":"d1"}},"highlight":{"require_field_match":false,"fields":{"txt":{},"name":{},"pii":{},"email":{},"*":{}},"highlight_query":{"query_string":{"query":"zqxcanary* OR words"}}}}"#.into(), 200, vec![]),
        ("POST", "/m/_search", r#"{"size":0,"suggest":{"a":{"text":"zqxcanarx wordz","term":{"field":"txt","suggest_mode":"always"}},"b":{"text":"zqxcanarxpii","term":{"field":"pii","suggest_mode":"always"}},"c":{"text":"zqxcanarx wordz","phrase":{"field":"txt"}},"d":{"text":"zqxcanarx","term":{"field":"name.kw","suggest_mode":"always"}}}}"#.into(), 200, vec![]),
        ("POST", "/m/_termvectors/1", r#"{"fields":["pii","name","name.kw","tags","email","email.keyword","txt","sha","rx"],"term_statistics":true}"#.into(), 200, vec![&pii, &name, &email]),
        ("POST", "/m/_termvectors/1", r#"{"fields":["*"],"term_statistics":true,"field_statistics":true}"#.into(), 200, vec![&pii]),
        ("GET", "/m/_termvectors/1", String::new(), 200, vec![]),
        ("POST", "/m/_mtermvectors", r#"{"docs":[{"_id":"1","fields":["txt","pii"]},{"_id":"2"}]}"#.into(), 200, vec![&pii]),
        ("POST", "/m/_explain/1", r#"{"query":{"match_all":{}}}"#.into(), 200, vec![]),
        ("GET", "/m/_field_caps?fields=*", String::new(), 200, vec![]),
        ("POST", "/_plugins/_ppl", s("source=m | sort docid | fields pii, name, email, tags, txt"), 200, vec![&pii, &name, &email]),
        ("POST", "/_plugins/_ppl", s("source=m | stats count() by pii, name"), 200, vec![&pii, &name]),
        ("POST", "/_plugins/_ppl", s("source=m | sort pii | fields docid, pii | head 2"), 200, vec![&pii]),
        ("POST", "/_plugins/_ppl", s("source=m | top pii"), 200, vec![&pii]),
        ("POST", "/_plugins/_ppl", s("source=m | dedup name | fields name"), 200, vec![]),
    ];
    // Every row is run and every failure reported: a row that stopped answering (a 400 where
    // it read the hash, a 200 where the field was refused) is a failure too.
    let mut failures: Vec<String> = Vec::new();
    for (m, u, body, status, holds) in &walk {
        let (s, text) = call_bytes(&c, m, u, body, mk.clone()).await;
        if text.to_lowercase().contains(CANARY) || text.contains("4242421") {
            failures.push(format!("{m} {u} {body} answered a clear value: {s} {text}"));
        } else if s != *status {
            failures.push(format!("{m} {u} {body} answered {s}, not {status}: {text}"));
        }
        for h in holds.iter().filter(|h| !text.contains(h.as_str())) {
            failures.push(format!("{m} {u} {body} doesn't answer the hash _source prints ({h}): {s} {text}"));
        }
    }
    assert!(failures.is_empty(), "{} rows:\n{}", failures.len(), failures.join("\n"));
    // No query matches a masked field, or a multi-field of one, by its clear value: a match
    // would say what the hash hides.
    let hits_of = |v: &Value| v.pointer(&["hits", "total", "value"]).and_then(Value::as_i64);
    for q in [
        r#"{"term":{"pii":"zqxcanarypii"}}"#,
        r#"{"prefix":{"pii":"zqx"}}"#,
        r#"{"wildcard":{"pii":"zqx*"}}"#,
        r#"{"range":{"pii":{"gte":"z"}}}"#,
        r#"{"exists":{"field":"pii"}}"#,
        r#"{"term":{"name.kw":"Zqxcanary Person"}}"#,
        r#"{"prefix":{"name.kw":"Zqx"}}"#,
        r#"{"term":{"email.keyword":"zqxcanary@example.com"}}"#,
        r#"{"prefix":{"email.keyword":"zqx"}}"#,
        r#"{"match":{"name":"zqxcanary"}}"#,
        r#"{"match":{"email":"zqxcanary"}}"#,
        r#"{"match":{"txt":"zqxcanary"}}"#,
        r#"{"term":{"tags":"zqxcanaryone"}}"#,
        r#"{"match":{"all":"zqxcanarypii"}}"#,
        r#"{"term":{"all.kw":"zqxcanarypii"}}"#,
        r#"{"prefix":{"all.kw":"zqx"}}"#,
        r#"{"exists":{"field":"all"}}"#,
        r#"{"term":{"meta._secret":"zqxcanarymeta"}}"#,
        r#"{"prefix":{"meta._secret":"zqx"}}"#,
        r#"{"exists":{"field":"meta._secret"}}"#,
        r#"{"term":{"flat":"zqxcanaryflat"}}"#,
        r#"{"prefix":{"flat":"zqx"}}"#,
        r#"{"term":{"flat.secret":"zqxcanaryflat"}}"#,
        r#"{"query_string":{"query":"zqxcanary*"}}"#,
        r#"{"multi_match":{"query":"zqxcanary","fields":["*"]}}"#,
        r#"{"simple_query_string":{"query":"zqxcanary*"}}"#,
        r#"{"script":{"script":"doc['pii'].size() > 0 && doc['pii'].value == 'zqxcanarypii'"}}"#,
        r#"{"script":{"script":"doc['name.kw'].size() > 0 && doc['name.kw'].value == 'Zqxcanary Person'"}}"#,
    ] {
        let (s, v) = call_as(&c, "POST", "/m/_search", &format!(r#"{{"size":0,"query":{q}}}"#), mk.clone()).await;
        assert!(s == 200 && hits_of(&v) == Some(0), "{q} matched a masked field by its clear value: {s} {}", v.to_json());
    }
    // Nor by its hash, nor `exists`, as on OpenSearch 3.9.0: the hashed values are for what
    // reads a value, never for a query. With a `derived` field in the request (queries look
    // the search's computed fields up then) the same, whatever the derived field is named.
    let derived = r#""derived":{"dv":{"type":"keyword","script":{"source":"emit('dv')"}}}"#;
    for q in [format!(r#"{{"term":{{"pii":"{pii}"}}}}"#), format!(r#"{{"prefix":{{"pii":"{}"}}}}"#, &pii[..6]), r#"{"wildcard":{"pii":"*"}}"#.to_string(), r#"{"exists":{"field":"pii"}}"#.to_string(), r#"{"exists":{"field":"name.kw"}}"#.to_string(), r#"{"term":{"pii":"zqxcanarypii"}}"#.to_string()] {
        for body in [format!(r#"{{"size":0,"query":{q}}}"#), format!(r#"{{"size":0,{derived},"query":{q}}}"#)] {
            let (s, v) = call_as(&c, "POST", "/m/_search", &body, mk.clone()).await;
            assert!(s == 200 && hits_of(&v) == Some(0), "{body} matched a masked field: {s} {}", v.to_json());
        }
    }
    let (s, v) = call_as(&c, "POST", "/m/_search", &format!(r#"{{"size":0,{derived},"query":{{"term":{{"dv":"dv"}}}}}}"#), mk.clone()).await;
    assert!(s == 200 && hits_of(&v) == Some(2), "the request's own derived field is still searched: {s} {}", v.to_json());
    // A derived field that reads a masked field, or takes its name, reads the hash.
    let reads = r#"{"_source":false,"derived":{"dv":{"type":"keyword","script":{"source":"emit(doc['pii'].value)"}},"name":{"type":"keyword","script":{"source":"emit(params._source.name)"}}},"fields":["dv","name"],"aggs":{"a":{"terms":{"field":"dv"}},"b":{"terms":{"field":"name"}}}}"#;
    let (s, text) = call_bytes(&c, "POST", "/m/_search", reads, mk.clone()).await;
    assert!(s == 200 && !text.to_lowercase().contains(CANARY) && text.contains(&pii) && text.contains(&name), "derived fields over masked ones: {s} {text}");
    for q in ["source=m | where pii = 'zqxcanarypii' | fields docid", "source=m | where like(pii, 'zqx%') | fields docid"] {
        let (s, v) = call_as(&c, "POST", "/_plugins/_ppl", &format!(r#"{{"query":"{q}"}}"#), mk.clone()).await;
        assert!(s == 200 && v.get("total").and_then(Value::as_i64) == Some(0), "{q}: {s} {}", v.to_json());
    }
    // A scroll's next page and a point in time's search read as any search does.
    let (s, v) = call_as(&c, "POST", "/m/_search?scroll=1m", r#"{"size":1,"sort":[{"docid":"asc"}],"_source":false,"docvalue_fields":["pii"]}"#, mk.clone()).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let page = format!(r#"{{"scroll":"1m","scroll_id":"{}"}}"#, v.get("_scroll_id").and_then(Value::as_str).unwrap_or_default());
    let (s, text) = call_bytes(&c, "POST", "/_search/scroll", &page, mk.clone()).await;
    assert!(s == 200 && !text.to_lowercase().contains(CANARY) && text.contains(r#""fields":{"pii":[""#), "a scroll's next page: {s} {text}");
    let (s, v) = call_as(&c, "POST", "/m/_search/point_in_time?keep_alive=1m", "", mk.clone()).await;
    assert_eq!(s, 200, "{}", v.to_json());
    let pit = format!(r#"{{"pit":{{"id":"{}"}},"sort":[{{"docid":"asc"}}],"docvalue_fields":["pii","name.kw"]}}"#, v.get("pit_id").and_then(Value::as_str).unwrap_or_default());
    let (s, text) = call_bytes(&c, "POST", "/_search", &pit, mk.clone()).await;
    assert!(s == 200 && !text.to_lowercase().contains(CANARY) && text.contains(&pii) && text.contains(&name), "a point in time's search: {s} {text}");

    // A document's values come in the hashes' order, never the clear values' (OpenSearch
    // 3.9.0 keeps the clear order there): `zqxcanaryone` sorts before `zqxcanarytwo`.
    let (s, v) = call_as(&c, "POST", "/m/_search", r#"{"_source":false,"query":{"term":{"docid":"d1"}},"docvalue_fields":["tags"]}"#, mk.clone()).await;
    let printed_tags: Vec<String> = v.pointer(&["hits", "hits"]).and_then(Value::as_array).and_then(|h| h.first()).and_then(|h| h.pointer(&["fields", "tags"])).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    let mut sorted = tags.clone();
    sorted.sort();
    assert!(s == 200 && printed_tags == sorted, "a document's masked values, in the hashes' order: {s} {}", v.to_json());

    // A value `_source` prints as it is (a number in a keyword field) has no masked value
    // anywhere else: nothing is answered that `_source` doesn't print.
    assert_eq!(call(&c, "PUT", "/m/_doc/3?refresh=true", r#"{"docid":"d3","kwn":4242}"#, None).await.0, 201);
    assert_eq!(call(&c, "PUT", "/_plugins/_security/api/roles/mk", &format!(r#"{{{cluster_permissions},"index_permissions":[{{"index_patterns":["m"],"fls":["~sha"],"masked_fields":["kwn","pii","sha"],{access}}}]}}"#), None).await.0, 200);
    let (s, text) = call_bytes(&c, "POST", "/m/_search", r#"{"query":{"term":{"docid":"d3"}},"docvalue_fields":["kwn"],"fields":["kwn"],"aggs":{"k":{"terms":{"field":"kwn"}}}}"#, mk.clone()).await;
    assert!(s == 200 && text.contains(r#""kwn":4242"#) && !text.contains(r#""fields""#) && text.contains(r#""buckets":[]"#), "a number in a masked keyword: {s} {text}");
    // A field that field security hides stays hidden when a mask names it too: mapped, with
    // no value, as any hidden field is.
    let (s, text) = call_bytes(&c, "POST", "/m/_search", r#"{"_source":false,"sort":[{"sha":"asc"}],"docvalue_fields":["sha"]}"#, mk.clone()).await;
    assert!(s == 200 && !text.contains(r#""fields""#) && !text.to_lowercase().contains(CANARY), "a field both hidden and masked: {s} {text}");

    // An include list that shows `email.keyword` only through the masked `email`.
    let inc = auth("inc");
    for (m, u, body, holds) in [
        ("POST", "/m/_search", r#"{"sort":[{"docid":"asc"}]}"#, true),
        ("POST", "/m/_search", r#"{"_source":false,"docvalue_fields":["email.keyword"],"fields":["email","email.keyword"],"sort":[{"email.keyword":"asc"}]}"#, true),
        ("POST", "/m/_search", r#"{"size":0,"aggs":{"e":{"terms":{"field":"email.keyword"}}}}"#, true),
        ("POST", "/m/_search", r#"{"_source":false,"script_fields":{"a":{"script":"doc['email.keyword'].size() == 0 ? '' : doc['email.keyword'].value"}}}"#, true),
        ("POST", "/m/_termvectors/1", r#"{"fields":["email","email.keyword"]}"#, true),
        ("GET", "/m/_field_caps?fields=*", "", false),
    ] {
        let (s, text) = call_bytes(&c, m, u, body, inc.clone()).await;
        assert!(s == 200 && !text.to_lowercase().contains(CANARY), "include list, {m} {u} {body} answered a clear value: {s} {text}");
        assert!(!holds || text.contains(&email), "include list, {m} {u} {body} doesn't answer the hash: {s} {text}");
    }
    let (s, v) = call_as(&c, "POST", "/m/_search", r#"{"size":0,"query":{"prefix":{"email.keyword":"zqx"}}}"#, inc).await;
    assert!(s == 200 && hits_of(&v) == Some(0), "include list, a query on the multi-field: {s} {}", v.to_json());
}

/// What a row of [`a_field_is_judged_by_its_own_path_whatever_its_name`] must not answer a
/// reader the field is hidden from.
enum Kept {
    /// These bytes, anywhere in the answer. A reader of everything gets them.
    Out(&'static str),
    /// A hit. A reader of everything gets one.
    NoHits,
}

/// Every consumer of a field, asked for `meta._secret` (values `mcanary1`..`mcanary3`):
/// method, path, body, and what a reader it is hidden from must not get.
fn own_path_rows(dialect: search_es::Dialect) -> Vec<(&'static str, &'static str, &'static str, Kept)> {
    use Kept::*;
    let mut rows = vec![
        ("POST", "/p/_search", r#"{"query":{"match_all":{}}}"#, Out("mcanary")),
        ("POST", "/p/_search", r#"{"size":0,"aggs":{"a":{"terms":{"field":"meta._secret"}}}}"#, Out("mcanary")),
        ("POST", "/p/_search", r#"{"_source":false,"query":{"term":{"meta._secret":"mcanary1"}}}"#, NoHits),
        ("POST", "/p/_search", r#"{"_source":false,"query":{"prefix":{"meta._secret":"mcan"}}}"#, NoHits),
        ("POST", "/p/_search", r#"{"_source":false,"query":{"exists":{"field":"meta._secret"}}}"#, NoHits),
        ("POST", "/p/_search", r#"{"_source":false,"query":{"query_string":{"query":"*canary1","fields":["meta.*"]}}}"#, NoHits),
        ("POST", "/p/_count", r#"{"query":{"wildcard":{"meta._secret":"*canary*"}}}"#, Out(r#""count":3"#)),
        ("POST", "/p/_search", r#"{"_source":false,"script_fields":{"a":{"script":"doc['meta._secret'].size() == 0 ? 'none' : doc['meta._secret'].value"}}}"#, Out("mcanary")),
        ("POST", "/p/_search", r#"{"_source":false,"sort":[{"meta._secret":"asc"}]}"#, Out("mcanary")),
        ("POST", "/p/_search", r#"{"_source":false,"fields":["meta.*"],"docvalue_fields":["meta._secret"]}"#, Out("mcanary")),
        ("POST", "/p/_search", r#"{"size":0,"aggs":{"t":{"top_hits":{"size":3,"_source":false,"docvalue_fields":["meta._secret"]}}}}"#, Out("mcanary")),
        ("POST", "/p/_search", r#"{"_source":false,"collapse":{"field":"meta._secret"}}"#, Out("mcanary")),
        ("POST", "/p/_search", r#"{"_source":false,"highlight":{"fields":{"meta._secret":{"highlight_query":{"wildcard":{"meta._secret":"*canary*"}}}}}}"#, Out("mcanary")),
        ("POST", "/p/_search", r#"{"size":0,"suggest":{"s":{"text":"mcanarx1","term":{"field":"meta._secret","suggest_mode":"always"}}}}"#, Out("mcanary")),
        ("POST", "/p/_termvectors/1", r#"{"fields":["meta._secret"],"term_statistics":true}"#, Out("mcanary")),
        // A guess, checked against the index's statistics.
        ("POST", "/p/_termvectors", r#"{"doc":{"meta":{"_secret":"mcanary1"}},"fields":["meta._secret"],"term_statistics":true}"#, Out("doc_freq")),
        ("GET", "/p/_doc/1", "", Out("mcanary")),
        // A hidden stored field through its alias, by a get and a multi get: an alias is hidden
        // with its target, whatever its own name.
        ("GET", "/p/_doc/1?stored_fields=al,hid", "", Out("mcanaryhid")),
        ("GET", "/p/_doc/1?stored_fields=*", "", Out("mcanaryhid")),
        ("POST", "/p/_mget?stored_fields=al", r#"{"ids":["1"]}"#, Out("mcanaryhid")),
        // An internal sub-field has no path of its own: it goes with its field (`title`).
        ("POST", "/p/_search", r#"{"_source":false,"query":{"term":{"title._index_prefix":"tca"}}}"#, NoHits),
    ];
    if dialect == search_es::Dialect::OpenSearch {
        rows.push(("POST", "/p/_search", r#"{"_source":false,"derived":{"d":{"type":"keyword","script":{"source":"emit(doc['meta._secret'].size() == 0 ? 'none' : doc['meta._secret'].value)"}}},"fields":["d"]}"#, Out("mcanary")));
        rows.push(("POST", "/_plugins/_ppl", r#"{"query":"source=p | where meta._secret = 'mcanary1' | fields vis"}"#, Out("v1")));
    } else {
        rows.push(("POST", "/_query", r#"{"query":"FROM p | STATS c = COUNT(*) BY meta._secret"}"#, Out("mcanary")));
        rows.push(("POST", "/_sql?format=json", r#"{"query":"SELECT vis FROM p WHERE \"meta._secret\" = 'mcanary1'"}"#, Out("v1")));
        rows.push(("POST", "/p/_eql/search", r#"{"query":"any where meta._secret == \"mcanary1\"","timestamp_field":"ts"}"#, Out("v1")));
    }
    rows
}

/// A rule about a field is asked of the field's own path, whatever the path looks like:
/// `meta._secret` under an object is `meta._secret`, never `meta` with an internal sub-field
/// (the mistake hid nothing of it from anything that reads the index: aggregations, queries,
/// scripts, sorts, doc values, highlights, suggesters, term vectors). Only a leaf field's real
/// internal sub-fields (`title._index_prefix`) go with their field. Every consumer is walked
/// for a role that excludes the field on both dialects and for one that masks it on
/// OpenSearch's; each row is first shown to answer a reader of everything.
#[tokio::test]
async fn a_field_is_judged_by_its_own_path_whatever_its_name() {
    let es = Cluster::in_memory("ownpath").await;
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("ownpathos") };
    let os = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let mapping = r#"{"mappings":{"properties":{"meta":{"properties":{"_secret":{"type":"keyword"},"plain":{"type":"keyword"}}},"title":{"type":"text","index_prefixes":{}},"vis":{"type":"keyword"},"ts":{"type":"date"},"hid":{"type":"keyword","store":true},"al":{"type":"alias","path":"hid"}}}}"#;
    let mut failures: Vec<String> = Vec::new();
    for (c, dialect) in [(&es, search_es::Dialect::Elasticsearch), (&os, search_es::Dialect::OpenSearch)] {
        let (s, v) = call(c, "PUT", "/p", mapping, None).await;
        assert!(s < 300, "{dialect:?} mapping: {s} {}", v.to_json());
        for i in 1..=3 {
            let doc = format!(r#"{{"meta":{{"_secret":"mcanary{i}","plain":"p{i}"}},"title":"tcanary harbor","vis":"v{i}","ts":"2026-01-0{i}T00:00:00Z","hid":"mcanaryhid{i}"}}"#);
            assert!(call(c, "PUT", &format!("/p/_doc/{i}?refresh=true"), &doc, None).await.0 < 300);
        }
        let readers: Vec<(&str, Option<String>)> = if dialect == search_es::Dialect::Elasticsearch {
            let role = r#"{"indices":[{"names":["p"],"privileges":["read"],"field_security":{"grant":["*"],"except":["meta._secret","title","hid"]}}]}"#;
            assert_eq!(call(c, "PUT", "/_security/role/fl", role, None).await.0, 200);
            assert_eq!(call(c, "PUT", "/_security/user/fl", r#"{"password":"fl-password-1","roles":["fl"]}"#, None).await.0, 200);
            vec![("excluded", Some(basic("fl")))]
        } else {
            for (m, u, b) in [
                ("PUT", "/_plugins/_security/api/roles/fl", r#"{"cluster_permissions":["cluster_composite_ops_ro"],"index_permissions":[{"index_patterns":["p"],"fls":["~meta._secret","~title","~hid"],"allowed_actions":["read"]}]}"#),
                ("PUT", "/_plugins/_security/api/roles/mk", r#"{"cluster_permissions":["cluster_composite_ops_ro"],"index_permissions":[{"index_patterns":["p"],"fls":["~title","~hid"],"masked_fields":["meta._secret"],"allowed_actions":["read"]}]}"#),
                ("PUT", "/_plugins/_security/api/internalusers/fl", r#"{"password":"Own-path-1234!"}"#),
                ("PUT", "/_plugins/_security/api/internalusers/mk", r#"{"password":"Own-path-1234!"}"#),
                ("PUT", "/_plugins/_security/api/rolesmapping/fl", r#"{"users":["fl"]}"#),
                ("PUT", "/_plugins/_security/api/rolesmapping/mk", r#"{"users":["mk"]}"#),
            ] {
                let (s, v) = call(c, m, u, b, None).await;
                assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
            }
            let auth = |u: &str| Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:Own-path-1234!"))));
            vec![("excluded", auth("fl")), ("masked", auth("mk"))]
        };
        for (m, uri, body, kept) in own_path_rows(dialect) {
            // The row has teeth: a reader of everything gets what the others must not.
            let (s, v) = call_bytes(c, m, uri, body, None).await;
            let teeth = match &kept {
                Kept::Out(bytes) => v.contains(bytes),
                Kept::NoHits => !v.contains(r#""hits":[]"#),
            };
            if s != 200 || !teeth {
                failures.push(format!("{dialect:?}, a reader of everything, {m} {uri} {body}: {s} {v}"));
            }
            for (who, auth) in &readers {
                let (s, v) = call_bytes(c, m, uri, body, auth.clone()).await;
                let leaks = match &kept {
                    Kept::Out(bytes) => v.contains(bytes),
                    Kept::NoHits => s == 200 && !v.contains(r#""hits":[]"#),
                };
                // Answered or refused, never a failure of the node, and never the value.
                if s >= 500 || leaks {
                    failures.push(format!("{dialect:?}, {who}, {m} {uri} {body}: {s} {v}"));
                }
            }
        }
        // What masks the field prints its hash in `_source`, the one value it has anywhere.
        if let Some((_, auth)) = readers.iter().find(|(w, _)| *w == "masked") {
            let (s, v) = call_bytes(c, "GET", "/p/_doc/1", "", auth.clone()).await;
            let hash = search_es::xpack::security::opensearch::mask("meta._secret", &search_es::xpack::security::opensearch::masking_salt(c), "mcanary1");
            assert!(s == 200 && v.contains(&hash), "the masked reader's _source: {s} {v}");
        }
    }
    assert!(failures.is_empty(), "{} rows:\n{}", failures.len(), failures.join("\n"));
}

/// A masking rule roll can't run never leaves a value as stored. OpenSearch Security's rules
/// are Java patterns; roll runs the `regex` crate's, which has no look-around and no
/// backreferences, and "all but the last four" is usually written with a lookahead. The role
/// API refuses such a rule and says why, and one stored before it did (or put in the state
/// some other way) hashes the value as a plain mask does.
#[tokio::test]
async fn a_masking_rule_that_cannot_be_run_never_answers_the_value() {
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("maskrule") };
    let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let role = |rule: &str| format!(r#"{{"cluster_permissions":["cluster_composite_ops_ro"],"index_permissions":[{{"index_patterns":["s"],"masked_fields":["{rule}"],"allowed_actions":["read"]}}]}}"#);
    for (m, u, b) in [
        ("PUT", "/s", r#"{"mappings":{"properties":{"pii":{"type":"keyword"}}}}"#.to_string()),
        ("PUT", "/s/_doc/1?refresh=true", r#"{"pii":"acanary-1234"}"#.to_string()),
        ("PUT", "/_plugins/_security/api/roles/old", role("pii::/x/::y")),
        ("PUT", "/_plugins/_security/api/internalusers/u", r#"{"password":"Mask-rule-1234!"}"#.to_string()),
        ("PUT", "/_plugins/_security/api/rolesmapping/old", r#"{"users":["u"]}"#.to_string()),
    ] {
        let (s, v) = call(&c, m, u, &b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    // Refused when written, by PUT and by PATCH, naming what isn't supported.
    for (rule, why) in [(r"pii::/.(?=.{4})/::*", "look-around"), (r"pii::/(a)\\1/::X", "backreferences"), ("pii::/a/::b::/c/", "replacement")] {
        let (s, v) = call(&c, "PUT", "/_plugins/_security/api/roles/new", &role(rule), None).await;
        assert!(s == 400 && v.to_json().contains(why), "PUT {rule}: {s} {}", v.to_json());
    }
    let patch = r#"[{"op":"add","path":"/new","value":{"index_permissions":[{"index_patterns":["s"],"masked_fields":["pii::/.(?=.{4})/::*"],"allowed_actions":["read"]}]}}]"#;
    let (s, v) = call(&c, "PATCH", "/_plugins/_security/api/roles", patch, None).await;
    assert!(s == 400 && v.to_json().contains("look-around"), "PATCH: {s} {}", v.to_json());
    assert_eq!(call(&c, "GET", "/_plugins/_security/api/roles/new", "", None).await.0, 404);
    // A role as an earlier build stored it: the same entry with the lookahead rule.
    let family = search_es::xpack::security::opensearch::Kind::Roles.family();
    let stored = c.state().metadata.xpack.get(family, "old").expect("the stored role").to_json();
    assert!(stored.contains("pii::/x/::y"), "{stored}");
    let old = parse(stored.replace("pii::/x/::y", r"pii::/.(?=.{4})/::*").as_bytes()).unwrap().unwrap();
    c.update(move |st| search_es::xpack::store::put(st, family, "old", old, 0).map(|_| ())).await.unwrap();
    let auth = Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("u:Mask-rule-1234!")));
    let hash = search_es::xpack::security::opensearch::mask("pii", &search_es::xpack::security::opensearch::masking_salt(&c), "acanary-1234");
    for (m, uri, body) in [("POST", "/s/_search", r#"{"query":{"match_all":{}}}"#), ("GET", "/s/_doc/1", ""), ("POST", "/s/_mget", r#"{"ids":["1"]}"#)] {
        let (s, v) = call_bytes(&c, m, uri, body, auth.clone()).await;
        assert!(s == 200 && v.contains(&hash) && !v.contains("acanary"), "{m} {uri}: {s} {v}");
    }
}

/// A `flattened` or `flat_object` field's root holds every key's values, whatever the keys
/// are named: a reader one key is hidden from (field level security, both dialects) or
/// masked for (OpenSearch Security) doesn't read the root, or the rule would change `_source`
/// and leave the value to a suggester, a script, a sort, an aggregation and
/// every query on the root (a match is a guess confirmed). The keys the reader may see are
/// still read by their own paths. Each row is first shown to answer a reader of everything.
#[tokio::test]
async fn a_hidden_key_is_never_read_through_its_fields_root() {
    use Kept::*;
    let es = Cluster::in_memory("flatroot").await;
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("flatrootos") };
    let os = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let mut failures: Vec<String> = Vec::new();
    for (c, dialect) in [(&es, search_es::Dialect::Elasticsearch), (&os, search_es::Dialect::OpenSearch)] {
        let elastic = dialect == search_es::Dialect::Elasticsearch;
        let mapping = format!(r#"{{"settings":{{"number_of_shards":1}},"mappings":{{"properties":{{"docid":{{"type":"keyword"}},"flat":{{"type":"{}"}}}}}}}}"#, if elastic { "flattened" } else { "flat_object" });
        let (s, v) = call(c, "PUT", "/fo", &mapping, None).await;
        assert!(s < 300, "{dialect:?} mapping: {s} {}", v.to_json());
        for i in 1..=3 {
            let doc = format!(r#"{{"docid":"d{i}","flat":{{"secret":"zqxcanaryflat{i}","open":"open{i}"}}}}"#);
            assert!(call(c, "PUT", &format!("/fo/_doc/{i}?refresh=true"), &doc, None).await.0 < 300);
        }
        let readers: Vec<(&str, Option<String>)> = if elastic {
            let role = r#"{"indices":[{"names":["fo"],"privileges":["read"],"field_security":{"grant":["*"],"except":["flat.secret"]}}]}"#;
            assert_eq!(call(c, "PUT", "/_security/role/fl", role, None).await.0, 200);
            assert_eq!(call(c, "PUT", "/_security/user/fl", r#"{"password":"fl-password-1","roles":["fl"]}"#, None).await.0, 200);
            vec![("an excluded key", Some(basic("fl")))]
        } else {
            let mut readers = Vec::new();
            for (name, what, rule) in [
                ("fl", "an excluded key", r#""fls":["~flat.secret"]"#),
                ("mk", "a masked key", r#""masked_fields":["flat.secret"]"#),
                ("mp", "a key masked by a pattern", r#""masked_fields":["flat.s*"]"#),
            ] {
                for (m, u, b) in [
                    ("PUT", format!("/_plugins/_security/api/roles/{name}"), format!(r#"{{"cluster_permissions":["cluster_composite_ops_ro"],"index_permissions":[{{"index_patterns":["fo"],{rule},"allowed_actions":["read"]}}]}}"#)),
                    ("PUT", format!("/_plugins/_security/api/internalusers/{name}"), r#"{"password":"Flat-root-1234!"}"#.to_string()),
                    ("PUT", format!("/_plugins/_security/api/rolesmapping/{name}"), format!(r#"{{"users":["{name}"]}}"#)),
                ] {
                    let (s, v) = call(c, m, &u, &b, None).await;
                    assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
                }
                readers.push((what, Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{name}:Flat-root-1234!"))))));
            }
            readers
        };
        let query = |q: &str| format!(r#"{{"_source":false,"query":{q}}}"#);
        let mut rows: Vec<(&str, &str, String, Kept)> = vec![
            ("POST", "/fo/_search", r#"{"query":{"match_all":{}}}"#.into(), Out("zqxcanaryflat")),
            ("POST", "/fo/_search", r#"{"size":0,"suggest":{"a":{"text":"zqxcanaryflax1","term":{"field":"flat","suggest_mode":"always"}}}}"#.into(), Out("zqxcanaryflat")),
            ("POST", "/fo/_search", r#"{"_source":false,"script_fields":{"a":{"script":"doc.containsKey('flat') && doc['flat'].size() > 0 ? doc['flat'] : 'none'"}}}"#.into(), Out("zqxcanaryflat")),
            ("POST", "/fo/_search", r#"{"_source":false,"sort":{"_script":{"type":"string","script":"doc.containsKey('flat') && doc['flat'].size() > 1 ? doc['flat'][1] : 'none'"}}}"#.into(), Out("zqxcanaryflat")),
            ("POST", "/fo/_search", query(r#"{"term":{"flat":"zqxcanaryflat1"}}"#), NoHits),
            ("POST", "/fo/_search", query(r#"{"prefix":{"flat":"zqx"}}"#), NoHits),
            ("POST", "/fo/_search", query(r#"{"wildcard":{"flat":"zqx*"}}"#), NoHits),
            ("POST", "/fo/_search", query(r#"{"match":{"flat":"zqxcanaryflat1"}}"#), NoHits),
            ("POST", "/fo/_search", query(r#"{"range":{"flat":{"gte":"zqx"}}}"#), NoHits),
            ("POST", "/fo/_search", query(r#"{"query_string":{"query":"zqxcanaryflat1"}}"#), NoHits),
            ("POST", "/fo/_search", query(r#"{"multi_match":{"query":"zqxcanaryflat1","fields":["*"]}}"#), NoHits),
            // The key by its own path.
            ("POST", "/fo/_search", query(r#"{"term":{"flat.secret":"zqxcanaryflat1"}}"#), NoHits),
            ("POST", "/fo/_search", query(r#"{"exists":{"field":"flat.secret"}}"#), NoHits),
        ];
        if elastic {
            // A `flattened` root has doc values; a `flat_object`'s refuses them for everyone.
            rows.push(("POST", "/fo/_search", r#"{"size":0,"aggs":{"a":{"terms":{"field":"flat"}}}}"#.into(), Out("zqxcanaryflat")));
            rows.push(("POST", "/fo/_search", r#"{"_source":false,"sort":[{"flat":"desc"}],"docvalue_fields":["flat"]}"#.into(), Out("zqxcanaryflat")));
        }
        for (m, uri, body, kept) in &rows {
            let (s, v) = call_bytes(c, m, uri, body, None).await;
            let teeth = match kept {
                Out(bytes) => v.contains(bytes),
                NoHits => !v.contains(r#""hits":[]"#),
            };
            if s != 200 || !teeth {
                failures.push(format!("{dialect:?}, a reader of everything, {m} {uri} {body}: {s} {v}"));
            }
            for (who, auth) in &readers {
                let (s, v) = call_bytes(c, m, uri, body, auth.clone()).await;
                let leaks = match kept {
                    Out(bytes) => v.contains(bytes),
                    NoHits => s == 200 && !v.contains(r#""hits":[]"#),
                };
                if s >= 500 || leaks {
                    failures.push(format!("{dialect:?}, {who}, {m} {uri} {body}: {s} {v}"));
                }
            }
        }
        // The key the reader may see is still read, by its own path.
        for (who, auth) in &readers {
            let (s, v) = call_as(c, "POST", "/fo/_search", &query(r#"{"term":{"flat.open":"open1"}}"#), auth.clone()).await;
            if (s, hits(&v)) != (200, 1) {
                failures.push(format!("{dialect:?}, {who}, the visible key: {s} {}", v.to_json()));
            }
        }
    }
    assert!(failures.is_empty(), "{} rows:\n{}", failures.len(), failures.join("\n"));
}

/// A link to a cluster `far` that is never reached: naming it beside a loopback leaves the
/// request as written.
/// The link `far` of [`a_loopback_remote_reads_exactly_as_the_local_request`]: it reaches no
/// cluster until it is given an answer for `_terms_enum` (a status and a body), and keeps
/// every request it was sent (its URI and its body).
#[derive(Default)]
struct FarLink {
    terms_enum: std::sync::Mutex<Option<(u16, String)>>,
    sent: std::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl search_es::remote::links::Links for FarLink {
    fn target(&self, address: &str) -> Option<String> {
        (address == "far").then(|| "far".into())
    }
    async fn may_link(&self, _local: &str, _target: &str) -> bool {
        true
    }
    async fn has_credentials(&self, _local: &str, _alias: &str) -> bool {
        true
    }
    async fn send(&self, _local: &str, _alias: &str, _target: &str, req: EsRequest) -> Result<search_es::rest::EsResponse, search_es::error::EsError> {
        self.sent.lock().unwrap().push((req.uri.clone(), String::from_utf8_lossy(&req.body).into_owned()));
        match self.terms_enum.lock().unwrap().clone().filter(|_| req.uri.contains("/_terms_enum")) {
            Some((status, body)) => Ok(search_es::rest::EsResponse { status, headers: Vec::new(), body: body.into(), head: false, stream: None }),
            None => Err(search_es::error::EsError::illegal_argument("the test's link reaches no cluster")),
        }
    }
}

/// Who sends a request of [`a_loopback_remote_reads_exactly_as_the_local_request`].
enum Sender {
    /// An `Authorization` header (`None`: the superuser).
    Auth(Option<String>),
    /// roll's per-index route: the owner narrowed to these index names.
    Scoped(&'static str),
    /// An `Authorization` header running as another user.
    RunAs(String, &'static str),
}

async fn send(c: &Cluster, method: &str, uri: &str, body: &str, who: &Sender) -> (u16, String) {
    let mut req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
    match who {
        Sender::Auth(Some(a)) => req.headers.push(("Authorization".into(), a.clone())),
        Sender::Auth(None) => {}
        Sender::RunAs(a, user) => {
            req.headers.push(("Authorization".into(), a.clone()));
            req.headers.push(("es-security-runas-user".into(), user.to_string()));
        }
        Sender::Scoped(scope) => {
            req.verified = Some(search_es::rest::Verified::ClusterUser("elastic".into()));
            req.headers.push((search_es::xpack::security::INDEX_SCOPE_HEADER.into(), scope.to_string()));
        }
    }
    let r = search_es::handle(c, req).await;
    (r.status, String::from_utf8_lossy(&r.body).into_owned())
}

/// An answer without what differs between two runs of one request (`took`, a context's id) or
/// says only that a remote was named (`_clusters`), and with the loopback's names (`loop:items`)
/// as the local ones (`items`).
fn settled(text: &str) -> String {
    fn walk(v: Value) -> Value {
        match v {
            Value::Obj(m) => Value::Obj(m.into_iter().filter(|(k, _)| !matches!(k.as_str(), "took" | "_scroll_id" | "pit_id" | "id" | "_clusters")).map(|(k, v)| (k, walk(v))).collect()),
            Value::Arr(a) => Value::Arr(a.into_iter().map(walk).collect()),
            Value::Str(s) => Value::Str(s.replace("loop:", "")),
            other => other,
        }
    }
    match parse(text.as_bytes()) {
        Ok(Some(v)) => walk(v).to_json(),
        _ => text.to_string(),
    }
}

/// What a reader gets of `items` named as `index` (`items`, or `loop:items` through the
/// loopback remote): every request that reads a loopback, each answer settled.
async fn reads_of(c: &Cluster, index: &str, who: &Sender) -> Vec<(String, u16, String)> {
    let mut out = Vec::new();
    let field = |text: &str, k: &str| parse(text.as_bytes()).ok().flatten().and_then(|v| v.get(k).and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
    for (what, m, path, body) in [
        ("count", "POST", "_count", r#"{"query":{"match_all":{}}}"#),
        ("count by a field", "POST", "_count", r#"{"query":{"term":{"tag":"t1"}}}"#),
        ("search", "POST", "_search", r#"{"sort":[{"n":"asc"}]}"#),
        ("terms enum", "POST", "_terms_enum", r#"{"field":"tag"}"#),
        ("graph", "POST", "_graph/explore", r#"{"query":{"match_all":{}},"controls":{"use_significance":false,"sample_size":100},"vertices":[{"field":"tag","min_doc_count":1,"shard_min_doc_count":1}]}"#),
        ("a vector tile", "GET", "_mvt/loc/0/0/0", ""),
        // What names the index in its answer, or in its own grammar.
        ("field caps", "GET", "_field_caps?fields=t*,n", ""),
        ("resolve", "GET", "/_resolve/index/{I}", ""),
        ("eql events", "POST", "_eql/search", r#"{"query":"any where n > 0","size":10}"#),
        ("an eql sequence", "POST", "_eql/search", r#"{"query":"sequence [any where n == 1] [any where n == 2]"}"#),
        ("sql", "POST", "/_sql?format=json", r#"{"query":"SELECT n, tenant FROM \"{I}\" ORDER BY n"}"#),
        ("es|ql", "POST", "/_query?filter_path=columns,values", r#"{"query":"FROM {I} METADATA _index | KEEP n, tenant, _index | SORT n"}"#),
    ] {
        // (In a body the expression is as written, not as a path encodes it.)
        let written = index.replace("%3C", "<").replace("%3E", ">");
        let uri = if path.starts_with('/') { path.replace("{I}", index) } else { format!("/{index}/{path}") };
        let (s, text) = send(c, m, &uri, &body.replace("{I}", &written), who).await;
        // A tile is bytes, with its own timings: its hits are counted by the index name each holds.
        let answer = if path.starts_with("_mvt") && s == 200 { format!("{} hits in the tile", text.matches("items").count()) } else { settled(&text) };
        out.push((what.to_string(), s, answer));
    }
    // A scroll: its first page, then the next by its id.
    let (s, first) = send(c, "POST", &format!("/{index}/_search?scroll=1m"), r#"{"size":1,"sort":[{"n":"asc"}]}"#, who).await;
    out.push(("a scroll".into(), s, settled(&first)));
    if s == 200 {
        let (s, next) = send(c, "POST", "/_search/scroll", &format!(r#"{{"scroll":"1m","scroll_id":"{}"}}"#, field(&first, "_scroll_id")), who).await;
        out.push(("a scroll's next page".into(), s, settled(&next)));
    }
    // A point in time: opened, then searched.
    let (s, pit) = send(c, "POST", &format!("/{index}/_pit?keep_alive=1m"), "", who).await;
    out.push(("a point in time".into(), s, settled(&pit)));
    if s == 200 {
        let (s, hits) = send(c, "POST", "/_search", &format!(r#"{{"pit":{{"id":"{}"}},"sort":[{{"n":"asc"}}]}}"#, field(&pit, "id")), who).await;
        out.push(("a point in time's search".into(), s, settled(&hits)));
    }
    out
}

/// A loopback remote is this node's own indices, and reading them through it is the local
/// read: `loop:items` answers each reader exactly what `items` answers it, for every request
/// that reads a loopback (`_count`, a search, a scroll, a point in time, `_terms_enum`,
/// `_graph/explore`, a vector tile, `_field_caps`, `_resolve/index`, EQL, SQL and ES|QL). A role query, field level security, the per-index route's
/// scope and a browser key's filter each bound it as they bound the local read: a loopback is
/// never a way around a restriction. `_rank_eval` names no remote unless a superuser asks.
#[tokio::test]
async fn a_loopback_remote_reads_exactly_as_the_local_request() {
    let mut cfg = search_es::ClusterConfig::new("loopread");
    cfg.unsealed_secrets = true;
    let far = std::sync::Arc::new(FarLink::default());
    cfg.links = Some(far.clone());
    let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    let mapping = r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"tenant":{"type":"keyword"},"tag":{"type":"keyword"},"n":{"type":"integer"},"loc":{"type":"geo_point"},"body":{"type":"text"},"@timestamp":{"type":"date"}}}}"#;
    for (m, u, b) in [
        ("PUT", "/items", mapping),
        ("PUT", "/items2", mapping),
        ("PUT", "/items2/_doc/9?refresh=true", r#"{"tenant":"a","tag":"u9","n":9,"loc":{"lat":1,"lon":1},"body":"quick fox","@timestamp":"2026-01-09T00:00:00Z"}"#),
        ("PUT", "/other", mapping),
        ("PUT", "/other/_doc/1?refresh=true", r#"{"tenant":"a","tag":"o1","n":1}"#),
        ("POST", "/_aliases", r#"{"actions":[{"add":{"index":"items","alias":"al-a","filter":{"term":{"tenant":"a"}}}}]}"#),
        ("PUT", "/_cluster/settings", r#"{"persistent":{"cluster.remote.loop.seeds":["127.0.0.1:9300"],"cluster.remote.far.seeds":["far"],"cluster.remote.dead.seeds":["10.255.255.1:9300"],"cluster.remote.lonely.seeds":["10.255.255.2:9300"]}}"#),
        ("PUT", "/_security/role/lo", r#"{"indices":[{"names":["lo*"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/user/lo", r#"{"password":"lo-password-1","roles":["lo"]}"#),
        ("PUT", "/_security/role/remfar", r#"{"indices":[{"names":["items"],"privileges":["read"]}],"remote_indices":[{"clusters":["far"],"names":["items","secret"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/user/remfar", r#"{"password":"remfar-password-1","roles":["remfar"]}"#),
        ("PUT", "/_security/role/two", r#"{"indices":[{"names":["items","items2"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/role/rem", r#"{"remote_indices":[{"clusters":["loop"],"names":["items"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/role/runner", r#"{"run_as":["dls"]}"#),
        ("PUT", "/_security/user/rem", r#"{"password":"rem-password-1","roles":["rem"]}"#),
        ("PUT", "/_security/user/runner", r#"{"password":"runner-password-1","roles":["runner"]}"#),
        ("PUT", "/_security/role/al", r#"{"indices":[{"names":["al-a"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/user/two", r#"{"password":"two-password-1","roles":["two"]}"#),
        ("PUT", "/_security/user/al", r#"{"password":"al-password-1","roles":["al"]}"#),
        ("PUT", "/_security/role/full", r#"{"indices":[{"names":["items"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/role/dls", r#"{"indices":[{"names":["items"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}]}"#),
        ("PUT", "/_security/role/fls", r#"{"indices":[{"names":["items"],"privileges":["read"],"field_security":{"grant":["tenant","n","loc","body","@timestamp"]}}]}"#),
        ("PUT", "/_security/user/full", r#"{"password":"full-password-1","roles":["full"]}"#),
        ("PUT", "/_security/user/dls", r#"{"password":"dls-password-1","roles":["dls"]}"#),
        ("PUT", "/_security/user/fls", r#"{"password":"fls-password-1","roles":["fls"]}"#),
    ] {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    for i in 1..=4 {
        let doc = format!(r#"{{"tenant":"{}","tag":"t{i}","n":{i},"loc":{{"lat":1,"lon":1}},"body":"quick fox","@timestamp":"2026-01-0{i}T00:00:00Z"}}"#, if i <= 2 { "a" } else { "b" });
        assert_eq!(call(&c, "PUT", &format!("/items/_doc/{i}?refresh=true"), &doc, None).await.0, 201);
    }
    let key = r#"{"name":"page","metadata":{"roll_browser":{"limits":{"allow_scripts":true}}},"role_descriptors":{"roll_browser":{"indices":[{"names":["items"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}]}}}"#;
    let (s, k) = call(&c, "POST", "/_security/api_key", key, None).await;
    assert_eq!(s, 200, "{}", k.to_json());
    let part = |f: &str| k.get(f).and_then(Value::as_str).unwrap_or_default().to_string();
    let browser = format!("ApiKey {}", base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", part("id"), part("api_key"))));

    // Each reader, with the local expression and the same through the loopback.
    let readers = [
        ("a reader of everything", Sender::Auth(Some(basic("full"))), "items", "loop:items"),
        ("a role query", Sender::Auth(Some(basic("dls"))), "items", "loop:items"),
        ("field level security", Sender::Auth(Some(basic("fls"))), "items", "loop:items"),
        ("the per-index route on the index", Sender::Scoped("items"), "items", "loop:items"),
        ("the per-index route on another index", Sender::Scoped("other"), "items", "loop:items"),
        ("a browser key", Sender::Auth(Some(browser)), "items", "loop:items"),
        // The expression is the local one whatever it holds: a wildcard is narrowed to what
        // the reader may read, an exclusion excludes, an alias brings its filter and is
        // authorized by its own name.
        ("a wildcard, a reader of one index", Sender::Auth(Some(basic("full"))), "it*", "loop:it*"),
        ("a wildcard, a reader of both", Sender::Auth(Some(basic("two"))), "it*", "loop:it*"),
        ("a wildcard and an exclusion", Sender::Auth(Some(basic("two"))), "it*,-items2", "loop:it*,-loop:items2"),
        ("an alias with a filter", Sender::Auth(Some(basic("al"))), "al-a", "loop:al-a"),
        ("an alias's index by its own name", Sender::Auth(Some(basic("al"))), "items", "loop:items"),
        // Privileges on the remote's indices are for a remote that isn't this cluster: the
        // loopback's are this cluster's own, read with the local privilege or not at all.
        ("a role with remote privileges only", Sender::Auth(Some(basic("rem"))), "items", "loop:items"),
        ("a request run as a reader under a role query", Sender::RunAs(basic("runner"), "dls"), "items", "loop:items"),
        // Other ways to write the expression: an alias pattern, date math, a selector.
        ("an alias pattern", Sender::Auth(Some(basic("dls"))), "items", "loop*:items"),
        ("date math", Sender::Auth(Some(basic("dls"))), "%3Citems%3E", "loop:%3Citems%3E"),
        ("a failure store selector", Sender::Auth(Some(basic("dls"))), "items::failures", "loop:items::failures"),
    ];
    let mut failures: Vec<String> = Vec::new();
    let count = |rows: &[(String, u16, String)], what: &str| rows.iter().find(|(w, _, _)| w == what).map(|(_, s, t)| (*s, t.clone())).unwrap_or_default();
    for (reader, who, plain, through) in &readers {
        let local = reads_of(&c, plain, who).await;
        let looped = reads_of(&c, through, who).await;
        if local.len() != looped.len() {
            failures.push(format!("{reader}: {} local answers, {} through the loopback", local.len(), looped.len()));
        }
        for ((what, ls, lt), (_, rs, rt)) in local.iter().zip(&looped) {
            // An answer is the same answer on both names. A refusal is a refusal on both,
            // whatever each calls it (EQL's local `Unknown index` is a 403 through the
            // loopback): never an answer through the loopback to what the local name refuses.
            let same = ls == rs && (*ls != 200 || lt == rt);
            let refused_on_both = *ls >= 400 && *rs >= 400;
            // The per-index route reads no remote name in a query's own grammar, a loopback's
            // included: less through the loopback, never more.
            let no_remote_in_a_query = matches!(who, Sender::Scoped(_)) && matches!(what.as_str(), "sql" | "es|ql") && *rs == 403;
            // (SQL takes no date math in a local table name, a gap of its own: nothing to compare.)
            let no_local_date_math = *reader == "date math" && what == "sql";
            if !(same || refused_on_both || no_remote_in_a_query || no_local_date_math) {
                failures.push(format!("{reader}, {what}: local {ls} {lt}\n  through the loopback {rs} {rt}"));
            }
        }
        // The restriction is there to bound: what each reader gets through the loopback.
        let (all, by_tag) = (count(&looped, "count"), count(&looped, "count by a field"));
        let expected: (u16, &str, &str) = match *reader {
            "a reader of everything" | "the per-index route on the index" => (200, r#""count":4"#, r#""count":1"#),
            "a role query" | "a browser key" | "a request run as a reader under a role query" | "an alias pattern" | "date math" => (200, r#""count":2"#, r#""count":1"#),
            "field level security" => (200, r#""count":4"#, r#""count":0"#),
            "a wildcard, a reader of one index" => (200, r#""count":4"#, r#""count":1"#),
            "a wildcard, a reader of both" => (200, r#""count":5"#, r#""count":1"#),
            "a wildcard and an exclusion" => (200, r#""count":4"#, r#""count":1"#),
            "an alias with a filter" => (200, r#""count":2"#, r#""count":1"#),
            _ => (0, "", ""),
        };
        if expected.0 != 0 && (all.0 != expected.0 || !all.1.contains(expected.1) || !by_tag.1.contains(expected.2)) {
            failures.push(format!("{reader}: counts through the loopback {all:?} {by_tag:?}"));
        }
        let terms = count(&looped, "terms enum").1;
        match *reader {
            "a wildcard, a reader of one index" | "a wildcard and an exclusion" if terms.contains("u9") || !terms.contains("t1") => failures.push(format!("{reader}: terms through the loopback {terms}")),
            "a wildcard, a reader of both" if !terms.contains("u9") => failures.push(format!("{reader}: terms through the loopback {terms}")),
            _ => {}
        }
        if matches!(*reader, "the per-index route on another index" | "an alias's index by its own name" | "a role with remote privileges only") && looped.iter().any(|(_, s, _)| *s == 200) {
            failures.push(format!("{reader}: an answer through the loopback {looped:?}"));
        }
        if *reader == "a reader of everything" && looped.iter().any(|(_, s, _)| *s != 200) {
            failures.push(format!("{reader}: not every request answers through the loopback {:?}", looped.iter().map(|(w, s, _)| (w, s)).collect::<Vec<_>>()));
        }
        if *reader == "a browser key" && (count(&looped, "search").1.contains(r#""tenant":"b""#) || !count(&looped, "search").1.contains(r#""tenant":"a""#)) {
            failures.push(format!("{reader}: the search through the loopback {:?}", count(&looped, "search")));
        }
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));

    // A request that names a link beside the loopback (by name, or by a pattern matching both)
    // reads neither, whatever the reader's roles say, a role on `*` and a superuser included.
    // A linked cluster's request names no further remote, the loopback included, for every
    // API that reads one. Nothing of the index is in either answer.
    for (m, u, b) in [("PUT", "/_security/role/star", r#"{"indices":[{"names":["*"],"privileges":["read"]}]}"#), ("PUT", "/_security/user/star", r#"{"password":"star-password-1","roles":["star"]}"#)] {
        assert_eq!(call(&c, m, u, b, None).await.0, 200);
    }
    let (s, k) = call(&c, "POST", "/_security/cross_cluster/api_key", r#"{"name":"link","access":{"search":[{"names":["items"]}]}}"#, None).await;
    assert_eq!(s, 200, "{}", k.to_json());
    let link_key = format!("ApiKey {}", k.get("encoded").and_then(Value::as_str).unwrap_or_default());
    let access = r#"{"cluster":"home","who":"user [a]","owner":"native:a","roles":[{"r0":{"cluster":[],"indices":[{"names":["items"],"privileges":["read"]}]}}]}"#;
    let (s, k) = call(&c, "POST", "/_security/cross_cluster/api_key", r#"{"name":"wide","access":{"search":[{"names":["*"]}]}}"#, None).await;
    assert_eq!(s, 200, "{}", k.to_json());
    let wide_key = format!("ApiKey {}", k.get("encoded").and_then(Value::as_str).unwrap_or_default());
    let wide = access.replace(r#""names":["items"]"#, r#""names":["*"]"#);
    // The three requests that read a loopback as local names, each with its own action. (The
    // tile asks for `tag`, so what a reader sees of the index is in its bytes.)
    let as_local = [
        ("POST", "_terms_enum", r#"{"field":"tag"}"#, "indices:data/read/xpack/termsenum/list"),
        (
            "POST",
            "_graph/explore",
            r#"{"query":{"match_all":{}},"controls":{"use_significance":false,"sample_size":100},"vertices":[{"field":"tag","min_doc_count":1,"shard_min_doc_count":1}]}"#,
            "indices:data/read/xpack/graph/explore",
        ),
        ("POST", "_mvt/loc/0/0/0", r#"{"fields":["tag"]}"#, "indices:data/read/search"),
    ];
    let tags = |text: &str| ["t1", "t2", "t3", "t4", "o1"].map(|t| text.contains(t));
    for (m, path, body, action) in as_local {
        for (reader, who) in [
            ("a reader", Sender::Auth(Some(basic("full")))),
            ("a role query", Sender::Auth(Some(basic("dls")))),
            ("a role on every name", Sender::Auth(Some(basic("star")))),
            ("a superuser", Sender::Auth(None)),
        ] {
            for index in ["loop:items,far:items", "*:items"] {
                let (s, text) = send(&c, m, &format!("/{index}/{path}"), body, &who).await;
                // `_terms_enum` and a tile cross a link: beside one that can't be reached
                // (skipped, the default) the loopback's part is read as the local name is, a
                // role query keeping its index from being enumerated. `_graph/explore`
                // crosses none, and one pattern naming a link and the loopback at once is no
                // expression of either: refused, with nothing of the index.
                if path != "_graph/explore" && index == "loop:items,far:items" {
                    // (A role query: no term, and a tile of its own two documents.)
                    let expected = match (path, reader) {
                        ("_terms_enum", "a role query") => [false; 5],
                        (_, "a role query") => [true, true, false, false, false],
                        _ => [true, true, true, true, false],
                    };
                    assert!(s == 200 && tags(&text) == expected, "a loopback and a link that is skipped, {reader}, {index}/{path}: {s} {text}");
                } else {
                    // The gate's own refusal by the names as written for a reader it can
                    // refuse (a 403); a role on every name and a superuser pass it and are
                    // refused after it (a 400).
                    let refused = if matches!(reader, "a reader" | "a role query") { 403 } else { 400 };
                    assert!(s == refused && !text.contains("t1") && !text.contains(r#""count""#), "a loopback and a link, {reader}, {index}/{path}: {s} {text}");
                }
            }
        }
        for index in ["loop:items", "loop:other"] {
            let mut req = if body.is_empty() { EsRequest::new(m, &format!("/{index}/{path}")) } else { EsRequest::json(m, &format!("/{index}/{path}"), body.to_string()) };
            req.headers.push(("Authorization".into(), link_key.clone()));
            req.headers.push(("x-roll-remote-access".into(), access.to_string()));
            let r = search_es::handle(&c, req).await;
            let text = String::from_utf8_lossy(&r.body).into_owned();
            assert!(r.status == 403 && !text.contains("t1") && !text.contains(r#""count""#), "a linked cluster's request naming a loopback, {index}/{path}: {} {text}", r.status);
        }
        // A link whose key and descriptor both grant every name (`*` would match the literal
        // `loop:other`) names no loopback either: refused as the request it is, by its own
        // action, not by a read it makes inside.
        let mut req = EsRequest::json(m, &format!("/loop:other/{path}"), body.to_string());
        req.headers.push(("Authorization".into(), wide_key.clone()));
        req.headers.push(("x-roll-remote-access".into(), wide.clone()));
        let r = search_es::handle(&c, req).await;
        let text = String::from_utf8_lossy(&r.body).into_owned();
        assert!(r.status == 403 && text.contains(&format!("action [{action}]")) && text.contains("loop:other") && !text.contains("o1"), "a linked cluster's request naming a loopback, every name granted, {path}: {} {text}", r.status);

        // An alias pattern over the loopback and a remote that can't be reached (`lo*`: `loop`
        // and `lonely`, which is skipped) names the loopback, as a search plans it: the
        // local request, read and authorized as the local names. A role on the local names
        // `lo*` is no role on `lo*:other`: the gate refuses it, on the index's own name.
        for reader in ["full", "dls"] {
            let who = Sender::Auth(Some(basic(reader)));
            let (ls, local) = send(&c, m, &format!("/items/{path}"), body, &who).await;
            let (rs, looped) = send(&c, m, &format!("/lo*:items/{path}"), body, &who).await;
            let same = if path.starts_with("_mvt") { tags(&local) == tags(&looped) } else { settled(&local) == settled(&looped) };
            assert!(ls == 200 && rs == 200 && same && (reader == "dls" || tags(&looped)[0]), "a pattern over the loopback and a skipped remote, {reader}, {path}: local {ls} {local}\n  through it {rs} {looped}");
        }
        let (s, text) = send(&c, m, &format!("/lo*:other/{path}"), body, &Sender::Auth(Some(basic("lo")))).await;
        assert!(s == 403 && text.contains(&format!("action [{action}]")) && text.contains("on indices [other]") && !text.contains("o1"), "a role on local names over a loopback pattern, {path}: {s} {text}");
    }

    for (m, uri) in [("GET", "/loop:items/_field_caps?fields=tag"), ("GET", "/_resolve/index/loop:items"), ("GET", "/_resolve/index/loop:it*")] {
        let mut req = EsRequest::new(m, uri);
        req.headers.push(("Authorization".into(), link_key.clone()));
        req.headers.push(("x-roll-remote-access".into(), access.to_string()));
        let r = search_es::handle(&c, req).await;
        let text = String::from_utf8_lossy(&r.body).into_owned();
        assert!(r.status == 403 && !text.contains(r#""keyword""#) && !text.contains(r#""name""#), "a linked cluster's request naming a loopback, {uri}: {} {text}", r.status);
    }

    // (A count too: the search family reads no loopback for a linked cluster's request.)
    for index in ["loop:items", "loop:other"] {
        let mut req = EsRequest::json("POST", &format!("/{index}/_count"), r#"{"query":{"match_all":{}}}"#.to_string());
        req.headers.push(("Authorization".into(), link_key.clone()));
        req.headers.push(("x-roll-remote-access".into(), access.to_string()));
        let r = search_es::handle(&c, req).await;
        let text = String::from_utf8_lossy(&r.body).into_owned();
        assert!(r.status == 403 && !text.contains(r#""count""#), "a linked cluster's count naming a loopback, {index}: {} {text}", r.status);
    }

    // A count crosses a link as a search does: beside one that can't be reached (skipped, the
    // default) the loopback's part is counted, under the reader's own role query.
    for (reader, who, n) in [("a reader", Sender::Auth(Some(basic("full"))), 4), ("a role query", Sender::Auth(Some(basic("dls"))), 2)] {
        for index in ["loop:items,far:items", "*:items"] {
            let (s, text) = send(&c, "POST", &format!("/{index}/_count"), r#"{"query":{"match_all":{}}}"#, &who).await;
            assert!(s == 200 && text.contains(&format!(r#""count":{n},"#)), "a count over a loopback and a link that is skipped, {reader}, {index}: {s} {text}");
        }
    }

    // A remote that is neither a link nor this node (nothing roll can reach) is skipped, as a
    // search skips it: a request that names only such remotes reads nothing, an empty answer
    // over no shards for whoever asks (never the empty list of names, which is every index);
    // beside the local index it is the local request. (`_graph/explore` refuses a request
    // that names no index, as it refuses a wildcard that matches none: its 404, for everyone.)
    for (m, path, body, _) in as_local {
        for who in [Sender::Auth(Some(basic("full"))), Sender::Auth(Some(basic("star"))), Sender::Auth(None)] {
            for index in ["dead:items", "lonely:items", "lon*:items", "lonely:items,-lonely:x", "dead:items,lonely:*"] {
                let (s, text) = send(&c, m, &format!("/{index}/{path}"), body, &who).await;
                let nothing = tags(&text) == [false; 5] && !text.contains("u9") && (path != "_terms_enum" || (text.contains(r#""terms":[]"#) && text.contains(r#""total":0"#)));
                let status = if path == "_graph/explore" { 404 } else { 200 };
                assert!(s == status && nothing && (s == 200 || text.contains("index_not_found_exception")), "only remotes that are skipped, {index}/{path}: {s} {text}");
            }
        }
        let who = Sender::Auth(Some(basic("full")));
        let (ls, local) = send(&c, m, &format!("/items/{path}"), body, &who).await;
        let (rs, beside) = send(&c, m, &format!("/items,lonely:items/{path}"), body, &who).await;
        let same = if path.starts_with("_mvt") { tags(&local) == tags(&beside) } else { settled(&local) == settled(&beside) };
        assert!(ls == 200 && rs == 200 && same && tags(&beside)[0], "the local index beside a skipped remote, {path}: local {ls} {local}\n  beside it {rs} {beside}");
    }
    let (ls, local) = send(&c, "POST", "/nomatch*/_graph/explore", as_local[1].2, &Sender::Auth(None)).await;
    assert!(ls == 404 && local.contains("index_not_found_exception"), "_graph/explore over a wildcard that matches no index: {ls} {local}");
    // (`loop:` is every index of the loopback the reader may read: the local `_all`.)
    let who = Sender::Auth(Some(basic("full")));
    let (ls, local) = send(&c, "POST", "/_all/_terms_enum", r#"{"field":"tag"}"#, &who).await;
    let (rs, looped) = send(&c, "POST", "/loop:/_terms_enum", r#"{"field":"tag"}"#, &who).await;
    assert!(ls == 200 && rs == 200 && local == looped && tags(&looped) == [true, true, true, true, false], "every index of the loopback: local {ls} {local}\n  through it {rs} {looped}");

    // `_terms_enum` over a link alone, by a reader with no privilege on that remote: the
    // remote is skipped, as a search skips it (no terms over no shards, as on 9.5.5).
    // Nothing is sent there for it.
    let sent = far.sent.lock().unwrap().len();
    let (s, text) = send(&c, "POST", "/far:items/_terms_enum", r#"{"field":"tag"}"#, &Sender::Auth(Some(basic("full")))).await;
    assert!(s == 200 && text.contains(r#""terms":[]"#) && text.contains(r#""total":0"#), "_terms_enum over a link, a reader without remote privileges: {s} {text}");
    assert_eq!(far.sent.lock().unwrap().len(), sent, "a reader without remote privileges reached the link: {:?}", far.sent.lock().unwrap().last());

    // The link answers. Its terms merge with the loopback's part in term order, a term of
    // both listed once, over the shards of both.
    let remfar = Sender::Auth(Some(basic("remfar")));
    let listed = |text: &str| parse(text.as_bytes()).ok().flatten().and_then(|v| v.get("terms").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>())).unwrap_or_default();
    let last_leg = || far.sent.lock().unwrap().iter().rev().find(|(uri, _)| uri.contains("_terms_enum")).cloned().unwrap_or_default();
    let legs = || far.sent.lock().unwrap().iter().filter(|(uri, _)| uri.contains("_terms_enum")).count();
    *far.terms_enum.lock().unwrap() = Some((200, r#"{"_shards":{"total":1,"successful":1,"failed":0},"terms":["f1","t2"],"complete":true}"#.into()));
    let (s, text) = send(&c, "POST", "/loop:items,far:items/_terms_enum", r#"{"field":"tag"}"#, &remfar).await;
    assert!(s == 200 && listed(&text) == ["f1", "t1", "t2", "t3", "t4"] && text.contains(r#""total":2"#), "a loopback's terms and a link's, merged: {s} {text}");
    assert!(last_leg().0.starts_with("/items/_terms_enum"), "the link's leg: {:?}", last_leg());
    // (A skipped remote beside the link is left out; the link's part is read.)
    let (s, text) = send(&c, "POST", "/lonely:items,far:items/_terms_enum", r#"{"field":"tag"}"#, &remfar).await;
    assert!(s == 200 && listed(&text) == ["f1", "t2"], "a link beside a skipped remote: {s} {text}");
    // An exclusion on the link is the link's, for a reader and a superuser alike.
    for who in [&remfar, &Sender::Auth(None)] {
        let (s, text) = send(&c, "POST", "/far:items,-far:secret/_terms_enum", r#"{"field":"tag"}"#, who).await;
        assert!(s == 200 && listed(&text) == ["f1", "t2"] && last_leg().0.starts_with("/items,-secret/_terms_enum"), "an exclusion on a link: {s} {text} {:?}", last_leg());
    }
    // An exclusion of the whole link that nothing before it named, or that leaves nothing,
    // is refused before anything is sent (Elasticsearch's 403 with no index named, the
    // superuser's too); after an expression of the link it takes the link out.
    let before = legs();
    for who in [&remfar, &Sender::Auth(None)] {
        for index in ["items,-far:*", "far:items,-far:*"] {
            let (s, text) = send(&c, "POST", &format!("/{index}/_terms_enum"), r#"{"field":"tag"}"#, who).await;
            assert!(s == 403 && text.contains("security_exception") && !text.contains("on indices") && !text.contains("t1"), "an exclusion of a whole link, {index}: {s} {text}");
        }
        let (s, text) = send(&c, "POST", "/items,far:items,-far:*/_terms_enum", r#"{"field":"tag"}"#, who).await;
        assert!(s == 200 && listed(&text) == ["t1", "t2", "t3", "t4"] && text.contains(r#""total":1"#), "a link named and then excluded: {s} {text}");
    }
    assert_eq!(legs(), before, "a request that excluded the link sent it a leg");
    // A browser key's five seconds go with every leg; another reader's timeout goes as written.
    let key = r#"{"name":"page-far","metadata":{"roll_browser":{"limits":{"allow_scripts":true}}},"role_descriptors":{"roll_browser":{"indices":[{"names":["items"],"privileges":["read"],"query":{"term":{"tenant":"a"}}}],"remote_indices":[{"clusters":["far"],"names":["items"],"privileges":["read"]}]}}}"#;
    let (s, k) = call(&c, "POST", "/_security/api_key", key, None).await;
    assert_eq!(s, 200, "{}", k.to_json());
    let part = |f: &str| k.get(f).and_then(Value::as_str).unwrap_or_default().to_string();
    let page = Sender::Auth(Some(format!("ApiKey {}", base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", part("id"), part("api_key"))))));
    for (who, sent) in [(&remfar, r#""timeout":"59s""#), (&page, r#""timeout":"5000ms""#)] {
        let (s, text) = send(&c, "POST", "/far:items/_terms_enum", r#"{"field":"tag","timeout":"59s"}"#, who).await;
        assert!(s == 200 && listed(&text) == ["f1", "t2"] && last_leg().1.contains(sent), "a leg's timeout, expected {sent}: {s} {text} {:?}", last_leg());
    }
    // A link that refuses its leg (one name of it the reader may not read there), and one
    // that can't be reached, are left out and nothing says so, whatever `skip_unavailable`
    // says: Elasticsearch 9.5.5's answer. The local part is read as it would be alone.
    let refused = r#"{"error":{"root_cause":[{"type":"security_exception","reason":"action [indices:data/read/xpack/termsenum/list] is unauthorized on indices [secret]"}],"type":"security_exception","reason":"action [indices:data/read/xpack/termsenum/list] is unauthorized on indices [secret]"},"status":403}"#;
    for skip in ["null", "false"] {
        assert_eq!(call(&c, "PUT", "/_cluster/settings", &format!(r#"{{"persistent":{{"cluster.remote.far.skip_unavailable":{skip}}}}}"#), None).await.0, 200);
        for answer in [Some((403, refused.to_string())), None] {
            *far.terms_enum.lock().unwrap() = answer.clone();
            let (s, text) = send(&c, "POST", "/loop:items,far:items,far:secret/_terms_enum", r#"{"field":"tag"}"#, &remfar).await;
            let whole = s == 200 && listed(&text) == ["t1", "t2", "t3", "t4"] && text.contains(r#""total":1,"successful":1,"failed":0"#) && text.contains(r#""complete":true"#);
            assert!(whole, "a link left out, skip_unavailable {skip}, its answer {answer:?}: {s} {text}");
            let (s, text) = send(&c, "POST", "/far:items,far:secret/_terms_enum", r#"{"field":"tag"}"#, &remfar).await;
            assert!(s == 200 && text.contains(r#""terms":[]"#) && text.contains(r#""total":0"#), "only a link left out, skip_unavailable {skip}, its answer {answer:?}: {s} {text}");
        }
    }
    assert_eq!(call(&c, "PUT", "/_cluster/settings", r#"{"persistent":{"cluster.remote.far.skip_unavailable":null}}"#, None).await.0, 200);

    // A request the gate refuses is refused by the gate, whatever its expressions would plan
    // to: no list of the cluster's remotes, and the same answer for an alias that exists and
    // one that doesn't. (A key bound to another workflow runs none of these.)
    let (s, k) = call(&c, "POST", "/_security/api_key", r#"{"name":"app","role_descriptors":{"r":{"indices":[{"names":["items"],"privileges":["read"]}],"restriction":{"workflows":["search_application_query"]}}}}"#, None).await;
    assert_eq!(s, 200, "{}", k.to_json());
    let bound = Sender::Auth(Some(format!("ApiKey {}", k.get("encoded").and_then(Value::as_str).unwrap_or_default())));
    for index in ["-*:*", "nosuch:x", "loop:items", "far:items", "items"] {
        let (s, text) = send(&c, "POST", &format!("/{index}/_terms_enum"), r#"{"field":"tag"}"#, &bound).await;
        assert!(s == 403 && !text.contains("far") && !text.contains("nosuch") && !text.contains("t1"), "a key the gate refuses, {index}: {s} {text}");
    }

    // A scroll and a point in time opened through the loopback are their opener's and their
    // searcher's as any are: another reader pages no scroll of it, and searches the point in
    // time under its own role query, or not at all without the index.
    let opener = Sender::Auth(Some(basic("full")));
    let (s, first) = send(&c, "POST", "/loop:items/_search?scroll=1m", r#"{"size":1,"sort":[{"n":"asc"}]}"#, &opener).await;
    assert_eq!(s, 200, "{first}");
    let page = format!(r#"{{"scroll":"1m","scroll_id":"{}"}}"#, parse(first.as_bytes()).ok().flatten().and_then(|v| v.get("_scroll_id").and_then(Value::as_str).map(str::to_string)).unwrap_or_default());
    let (s, text) = send(&c, "POST", "/_search/scroll", &page, &Sender::Auth(Some(basic("dls")))).await;
    assert!(s == 404 && !text.contains("t2"), "another reader's page of a scroll through the loopback: {s} {text}");
    let (s, pit) = send(&c, "POST", "/loop:items/_pit?keep_alive=1m", "", &opener).await;
    assert_eq!(s, 200, "{pit}");
    let by_pit = format!(r#"{{"pit":{{"id":"{}"}},"sort":[{{"n":"asc"}}]}}"#, parse(pit.as_bytes()).ok().flatten().and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_string)).unwrap_or_default());
    let (s, text) = send(&c, "POST", "/_search", &by_pit, &Sender::Auth(Some(basic("dls")))).await;
    assert!(s == 200 && text.contains(r#""total":{"value":2"#) && !text.contains(r#""tenant":"b""#) && text.contains(r#""_index":"loop:items""#), "a point in time through the loopback, searched under a role query: {s} {text}");
    let (s, text) = send(&c, "POST", "/_search", &by_pit, &Sender::Auth(Some(basic("rem")))).await;
    assert!(s == 403 && !text.contains("t1"), "a point in time through the loopback, searched without the index: {s} {text}");

    // The OpenSearch dialect reads a loopback through a count and a scroll the same way.
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("loopreados") };
    let os = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
    for (m, u, b) in [
        ("PUT", "/items", mapping),
        ("PUT", "/_cluster/settings", r#"{"persistent":{"cluster.remote.loop.seeds":["127.0.0.1:9300"]}}"#),
        ("PUT", "/_plugins/_security/api/roles/dls", r#"{"cluster_permissions":["cluster_composite_ops_ro"],"index_permissions":[{"index_patterns":["items"],"dls":"{\"term\":{\"tenant\":\"a\"}}","allowed_actions":["read"]}]}"#),
        ("PUT", "/_plugins/_security/api/internalusers/dls", r#"{"password":"Loop-read-1234!"}"#),
        ("PUT", "/_plugins/_security/api/rolesmapping/dls", r#"{"users":["dls"]}"#),
    ] {
        let (s, v) = call(&os, m, u, b, None).await;
        assert!(s < 300, "OpenSearch, {m} {u}: {s} {}", v.to_json());
    }
    for i in 1..=4 {
        let doc = format!(r#"{{"tenant":"{}","tag":"t{i}","n":{i},"body":"quick fox"}}"#, if i <= 2 { "a" } else { "b" });
        assert_eq!(call(&os, "PUT", &format!("/items/_doc/{i}?refresh=true"), &doc, None).await.0, 201);
    }
    let who = Sender::Auth(Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("dls:Loop-read-1234!"))));
    let (local, looped) = (reads_of(&os, "items", &who).await, reads_of(&os, "loop:items", &who).await);
    for ((what, ls, lt), (_, rs, rt)) in local.iter().zip(&looped) {
        assert!(ls == rs && (*ls != 200 || lt == rt), "OpenSearch, a role query, {what}: local {ls} {lt}\n  through the loopback {rs} {rt}");
    }
    let (all, scroll) = (count(&looped, "count"), count(&looped, "a scroll"));
    assert!(all.0 == 200 && all.1.contains(r#""count":2"#) && scroll.0 == 200 && !scroll.1.contains(r#""tenant":"b""#), "OpenSearch, a role query through the loopback: {all:?} {scroll:?}");

    // `_rank_eval` is authorized on its names as written: a remote's are no index a role grants.
    let eval = r#"{"requests":[{"id":"q","request":{"query":{"match_all":{}}},"ratings":[{"_index":"items","_id":"1","rating":1}]}],"metric":{"precision":{"k":4}}}"#;
    let (s, text) = send(&c, "POST", "/loop:items/_rank_eval", eval, &Sender::Auth(Some(basic("full")))).await;
    assert!(s == 403 && text.contains("indices:data/read/rank_eval") && text.contains("loop:items"), "_rank_eval over a remote, a reader: {s} {text}");
    assert_eq!(send(&c, "POST", "/items/_rank_eval", eval, &Sender::Auth(Some(basic("full")))).await.0, 200);
    // A superuser's is searched, its hits rated by the index's own name (one of four is rated).
    let (s, text) = send(&c, "POST", "/loop:items/_rank_eval", eval, &Sender::Auth(None)).await;
    assert!(s == 200 && text.contains(r#""metric_score":0.25"#) && text.contains(r#""_index":"loop:items""#), "_rank_eval over a remote, a superuser: {s} {text}");
}

/// A row of [`a_terms_enum_wildcard_lists_only_what_its_reader_may_enumerate`]: the reader, how
/// it sends, the expression and the field; then the status, and the terms and shards of an
/// answer.
type TermsRow = (&'static str, Sender, &'static str, &'static str, u16, &'static [&'static str], i64);

/// `_terms_enum` narrows a wildcard to the indices its reader may enumerate, as Elasticsearch
/// 9.5.5 does (roll refused the request, naming the others). What it answers then is only
/// that: never a term of an index the wildcard reached and the reader may not read, of one
/// its role query keeps it from enumerating, or of a field hidden from it there. A name the
/// reader may not read still refuses the request, wherever it stands, and the same holds
/// through a loopback remote and under roll's per-index route.
#[tokio::test]
async fn a_terms_enum_wildcard_lists_only_what_its_reader_may_enumerate() {
    let c = Cluster::in_memory("tewild").await;
    let mapping = r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"tag":{"type":"keyword"},"tenant":{"type":"keyword"},"open":{"type":"keyword"}}}}"#;
    for i in ["te-a1", "te-a2", "te-b1"] {
        assert_eq!(call(&c, "PUT", &format!("/{i}"), mapping, None).await.0, 200);
        assert_eq!(call(&c, "PUT", &format!("/{i}/_doc/1?refresh=true"), &format!(r#"{{"tag":"t-{i}","tenant":"a","open":"o-{i}"}}"#), None).await.0, 201);
    }
    for (m, u, b) in [
        ("PUT", "/_cluster/settings", r#"{"persistent":{"cluster.remote.loop.seeds":["127.0.0.1:9300"]}}"#),
        ("PUT", "/_security/role/one", r#"{"indices":[{"names":["te-a1"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/role/none", r#"{"indices":[{"names":["zz-*"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/role/dls", r#"{"indices":[{"names":["te-a1"],"privileges":["read"],"query":{"term":{"tenant":"a"}}},{"names":["te-a2"],"privileges":["read"]}]}"#),
        ("PUT", "/_security/role/fls", r#"{"indices":[{"names":["te-a1"],"privileges":["read"],"field_security":{"grant":["*"],"except":["tag"]}},{"names":["te-a2"],"privileges":["read"]}]}"#),
    ] {
        let (s, v) = call(&c, m, u, b, None).await;
        assert!(s < 300, "{m} {u}: {s} {}", v.to_json());
    }
    for u in ["one", "none", "dls", "fls"] {
        assert_eq!(call(&c, "PUT", &format!("/_security/user/{u}"), &format!(r#"{{"password":"{u}-password-1","roles":["{u}"]}}"#), None).await.0, 200);
    }
    let user = |u: &str| Sender::Auth(Some(basic(u)));
    let rows: Vec<TermsRow> = vec![
        ("a reader of one index", user("one"), "te-*", "tag", 200, &["t-te-a1"], 1),
        ("a reader of one index", user("one"), "te-a1", "tag", 200, &["t-te-a1"], 1),
        ("a reader of one index", user("one"), "te-b1", "tag", 403, &[], 0),
        ("a reader of one index", user("one"), "te-a1,te-b*", "tag", 200, &["t-te-a1"], 1),
        ("a reader of one index", user("one"), "te-a*,-te-a2", "tag", 200, &["t-te-a1"], 1),
        ("a reader of one index", user("one"), "te-b1,te-a*", "tag", 403, &[], 0),
        ("a reader of one index", user("one"), "_all", "tag", 200, &["t-te-a1"], 1),
        ("a reader of one index", user("one"), "*", "tag", 200, &["t-te-a1"], 1),
        ("a reader of none", user("none"), "te-*", "tag", 200, &[], 0),
        ("a reader of none", user("none"), "te-a1", "tag", 403, &[], 0),
        ("a reader of none", user("none"), "te-a1,te-b*", "tag", 403, &[], 0),
        ("a reader of none", user("none"), "_all", "tag", 200, &[], 0),
        // An index the wildcard reaches and the reader may read, but not enumerate.
        ("a role query on one of two", user("dls"), "te-a*", "tag", 200, &["t-te-a2"], 1),
        ("a role query on one of two", user("dls"), "te-*", "open", 200, &["o-te-a2"], 1),
        // (A shard whose field is hidden is asked, and counted, and has no term of it.)
        ("the field hidden on one of two", user("fls"), "te-a*", "tag", 200, &["t-te-a2"], 2),
        ("the field hidden on one of two", user("fls"), "te-*", "open", 200, &["o-te-a1", "o-te-a2"], 2),
        // The same through a loopback remote, and under the per-index route.
        ("a reader of one index, through a loopback", user("one"), "loop:te-*", "tag", 200, &["t-te-a1"], 1),
        ("a reader of one index, through a loopback", user("one"), "loop:te-b1", "tag", 403, &[], 0),
        ("a reader of none, through a loopback", user("none"), "loop:te-*", "tag", 200, &[], 0),
        ("a role query on one of two, through a loopback", user("dls"), "loop:te-a*", "tag", 200, &["t-te-a2"], 1),
        ("the per-index route", Sender::Scoped("te-a1"), "te-*", "tag", 200, &["t-te-a1"], 1),
        ("the per-index route", Sender::Scoped("te-a1"), "te-b1", "tag", 403, &[], 0),
        ("a reader of everything", Sender::Auth(None), "te-*", "tag", 200, &["t-te-a1", "t-te-a2", "t-te-b1"], 3),
    ];
    let mut failures: Vec<String> = Vec::new();
    for (reader, who, index, field, status, terms, shards) in &rows {
        let (s, text) = send(&c, "POST", &format!("/{index}/_terms_enum"), &format!(r#"{{"field":"{field}"}}"#), who).await;
        let v = parse(text.as_bytes()).ok().flatten().unwrap_or(Value::Null);
        let got: Vec<&str> = v.get("terms").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let total = v.pointer(&["_shards", "total"]).and_then(Value::as_i64).unwrap_or(0);
        // A refusal holds no term at all; an answer holds exactly the expected terms.
        let right = s == *status && if *status == 200 { got == *terms && total == *shards } else { !text.contains("t-te-") && !text.contains("o-te-") };
        if !right {
            failures.push(format!("{reader}, {index} [{field}]: {s} {text}\n  expected {status} {terms:?} over {shards} shards"));
        }
    }
    assert!(failures.is_empty(), "{} rows:\n{}", failures.len(), failures.join("\n"));
}

/// A new password waits for its turn between what was read and what is written: what somebody else changed meanwhile stays, and
/// whoever waited hears of it.
#[tokio::test]
async fn a_change_that_waited_for_its_turn_undoes_nobody_elses() {
    use search_es::xpack::security::turns::{Turn, Turns};
    use std::sync::Arc;
    struct Line(Arc<tokio::sync::Semaphore>);
    impl Turns for Line {
        fn turn(&self) -> std::pin::Pin<Box<dyn Future<Output = Turn> + Send + '_>> {
            Box::pin(async { Ok(Box::new(self.0.clone().acquire_owned().await.unwrap()) as _) })
        }
    }
    let cfg = search_es::ClusterConfig { dialect: search_es::Dialect::OpenSearch, unsealed_secrets: true, ..search_es::ClusterConfig::new("turns") };
    let c = Arc::new(Cluster::open(cfg, Arc::new(search_es::MemoryStore::new())).await.unwrap());
    let line = Arc::new(tokio::sync::Semaphore::new(1));
    assert!(c.xpack.password_turns.set(Box::new(Line(line.clone()))).is_ok());
    let user = |n: &str| format!("/_plugins/_security/api/internalusers/{n}");
    let basic = |up: &str| Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(up)));
    for n in ["ann", "bob"] {
        let (s, v) = call(&c, "PUT", &user(n), r#"{"password":"Mt-pass-1234!","backend_roles":["one"]}"#, None).await;
        assert!(s < 300, "{}", v.to_json());
    }
    let later = |method: &'static str, uri: &str, body: &'static str, auth: Option<String>| {
        let (c, uri) = (c.clone(), uri.to_string());
        tokio::spawn(async move { call_as(&c, method, &uri, body, auth).await.0 })
    };
    let roles = async |n: &str| call(&c, "GET", &user(n), "", None).await.1.get(n).and_then(|u| u.get("backend_roles")).map(Value::to_json);
    let settle = || tokio::time::sleep(std::time::Duration::from_millis(50));

    // Bob's password and roles are changed in one request, which waits; meanwhile his roles are taken away.
    let held = line.clone().acquire_owned().await.unwrap();
    let both = r#"[{"op":"add","path":"/bob/password","value":"Mt-pass-5678!"},{"op":"add","path":"/bob/description","value":"b"}]"#;
    let waits = later("PATCH", "/_plugins/_security/api/internalusers", both, None);
    settle().await;
    let (s, v) = call(&c, "PATCH", &user("bob"), r#"[{"op":"replace","path":"/backend_roles","value":[]}]"#, None).await;
    assert_eq!(s, 200, "{}", v.to_json());
    drop(held);
    assert_eq!(waits.await.unwrap(), 409);
    assert_eq!(roles("bob").await.as_deref(), Some("[]"));

    // Another user's change is no reason.
    let held = line.clone().acquire_owned().await.unwrap();
    let waits = later("PATCH", "/_plugins/_security/api/internalusers", both, None);
    settle().await;
    assert_eq!(call(&c, "PATCH", &user("ann"), r#"[{"op":"replace","path":"/backend_roles","value":["two"]}]"#, None).await.0, 200);
    drop(held);
    assert_eq!(waits.await.unwrap(), 200);
    assert_eq!(roles("ann").await.as_deref(), Some(r#"["two"]"#));

    // Ann changes her password herself, and an admin gives her another one first.
    let account = "/_plugins/_security/api/account";
    let ann = basic("ann:Mt-pass-1234!");
    assert_eq!(call_as(&c, "GET", account, "", ann.clone()).await.0, 200);
    let held = line.clone().acquire_owned().await.unwrap();
    let waits = later("PUT", account, r#"{"current_password":"Mt-pass-1234!","password":"Mt-pass-hers1!"}"#, ann);
    settle().await;
    let hash = search_es::xpack::security::hash_password("Mt-pass-admins1!");
    assert_eq!(call(&c, "PATCH", &user("ann"), &format!(r#"[{{"op":"add","path":"/hash","value":"{hash}"}}]"#), None).await.0, 200);
    drop(held);
    assert_eq!(waits.await.unwrap(), 400);
    assert_eq!(call_as(&c, "GET", account, "", basic("ann:Mt-pass-admins1!")).await.0, 200);
}
